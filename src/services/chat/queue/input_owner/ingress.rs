#[cfg(any(test, feature = "test-support"))]
use super::admission::Admission;
use super::admission::AdmissionTicket;
use crate::domain::ids::{ChannelId, MessageId};
use crate::domain::provider::ProviderKind;
use crate::services::chat::{
    Intervention, MailboxEnqueueOutcome, SharedData, session_runtime::intake_parent_id,
    shared_state::TurnIo,
};
use crate::services::cluster::intake_turn::IntakeExecution;
use crate::services::session_host::surface_policy::{Relation, relation};
use crate::services::tui_o::cutover::with_boot_channels;
use crate::services::tui_o::ownership::{GatewayOwnership, OwnershipGate};
use crate::services::turn_orchestrator::{
    ChannelMailboxHandle, EnqueueRefusalReason, PendingQueueItem, QueuePersistenceContext,
    queued_head::v2_types::InputLocation,
};
use serde_json::json;
use sha2::{Digest, Sha256};

pub struct EnqueueCustody {
    pub transaction: sqlx::Transaction<'static, sqlx::Postgres>,
    pub gateway: std::sync::Arc<OwnershipGate>,
    pub execution: Option<std::sync::Arc<OwnershipGate>>,
    pub needs_gateway: bool,
}

impl EnqueueCustody {
    pub fn current(&self) -> bool {
        let gateway = self.gateway.current();
        gateway != GatewayOwnership::Lost
            && (!self.needs_gateway || matches!(gateway, GatewayOwnership::Owned { .. }))
            && self
                .execution
                .as_ref()
                .is_none_or(|gate| gate.current() != GatewayOwnership::Lost)
    }

    pub(in crate::services::chat::queue) async fn release(self) {
        if let Err(error) = self.transaction.rollback().await {
            tracing::warn!(%error, "could not release writer custody transaction");
        }
    }
}

pub(in crate::services::chat::queue) async fn commit_in_custody<T: Send + 'static>(
    custody: Option<EnqueueCustody>,
    write: impl std::future::Future<Output = T> + Send + 'static,
) -> Result<T, tokio::sync::oneshot::error::RecvError> {
    let Some(tx) = custody else {
        return Ok(write.await);
    };
    let (reply, done) = tokio::sync::oneshot::channel();
    drop(crate::services::chat::task_supervisor::spawn_observed(
        "writer_custody_enqueue",
        async move {
            if reply.is_closed() || !tx.current() {
                tx.release().await;
                return;
            }
            let result = write.await;
            tx.release().await;
            let _ = reply.send(result);
        },
    ));
    done.await
}

tokio::task_local! { static NOTICE_CLAIMED: bool; }
#[cfg(any(test, feature = "test-support"))]
#[path = "ingress_hook_test_support.rs"]
mod ingress_hook_tests;
#[cfg(any(test, feature = "test-support"))]
pub use ingress_hook_tests::BEFORE_RESUME;

pub async fn notice_claimed<F: std::future::Future>(claimed: bool, future: F) -> F::Output {
    NOTICE_CLAIMED.scope(claimed, future).await
}

const PENDING_CONTRACT: &str = "Pending은 Accepted·Consumed·재접수 가능한 일반 오류가 아니다. 재호출·복구에서 원 입력과 identity를 유지한다.";

#[derive(Debug, PartialEq, Eq)]
pub struct OwnerPending(pub AdmissionTicket);

impl std::fmt::Display for OwnerPending {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "owner admission pending ({}): {PENDING_CONTRACT}",
            self.0.as_str()
        )
    }
}

impl std::error::Error for OwnerPending {}

#[derive(Debug, PartialEq, Eq)]
pub enum Intake {
    Accepted,
    Pending(OwnerPending),
    Rejected(String),
    Unpublished(String),
    Refused(EnqueueRefusalReason),
}

type Error = Box<dyn std::error::Error + Send + Sync>;

impl Intake {
    pub fn live(self) -> Result<IntakeExecution, Error> {
        match self {
            Self::Accepted => Ok(IntakeExecution::Executed),
            Self::Pending(pending) => Err(Box::new(pending)),
            Self::Rejected(reason) | Self::Unpublished(reason) => Err(reason.into()),
            Self::Refused(reason) => Err(reason.as_str().into()),
        }
    }

    pub fn worker(self) -> Result<IntakeExecution, Error> {
        match self {
            Self::Pending(_) => Ok(IntakeExecution::Deferred),
            other => other.live(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hold {
    SessionSwitch,
    RestartRecovery,
    Uploads,
    ScreenMissing,
    Modal,
    ScreenContention,
    OwnerChange,
}

const MODAL_NOTICE: &str = "글을 보관했어요. 작업 창에서 질문에 답하면 글을 자동으로 전달해요.";
const QUEUE_NOTICE: &str = "글을 보관했어요. 준비되면 자동으로 전달해요. 따로 하실 일은 없어요.";

pub(super) fn waiting_message(
    title: &str,
    body: String,
    recipient: Option<u64>,
) -> (String, Option<&str>) {
    match recipient {
        Some(id) => (format!("<@{id}> {body}"), None),
        None => (body, Some(title)),
    }
}

impl Hold {
    #[cfg(any(test, feature = "test-support"))]
    pub const ALL: [Self; 7] = [
        Self::SessionSwitch,
        Self::RestartRecovery,
        Self::Uploads,
        Self::ScreenMissing,
        Self::Modal,
        Self::ScreenContention,
        Self::OwnerChange,
    ];

    pub fn notice(self) -> String {
        if self.waits_for_person() {
            MODAL_NOTICE
        } else {
            QUEUE_NOTICE
        }
        .into()
    }

    pub fn waits_for_person(self) -> bool {
        matches!(self, Self::Modal)
    }

    pub fn is_notice(text: &str) -> bool {
        let text = text
            .strip_prefix("<@")
            .and_then(|tail| tail.split_once("> "))
            .filter(|(id, _)| id.parse::<u64>().is_ok())
            .map_or(text, |(_, body)| body);
        matches!(
            text.trim(),
            QUEUE_NOTICE
                | MODAL_NOTICE
                | "글을 보관했어요. 작업 창에서 질문에 답하면 자동으로 전달해요."
                | "큐에 들어갔습니다"
        ) || text.starts_with("답을 기다리고 있어요. [위 ")
            && text.ends_with("답하면 글을 자동으로 전달해요.")
            || text.starts_with("[위 ") && text.ends_with("에 보낸 답을 확인하고 있어요.")
    }

    #[cfg(unix)]
    pub fn from_refusal(refusal: super::refusal::Refusal) -> Option<Self> {
        use super::refusal::{Cause, Refusal};
        let Refusal::BeforeKey(cause) = refusal else {
            return None;
        };
        match cause {
            Cause::SessionSwitch => Some(Self::SessionSwitch),
            Cause::RestartRecovery => Some(Self::RestartRecovery),
            Cause::Uploads => Some(Self::Uploads),
            Cause::Modal => Some(Self::Modal),
            Cause::WriterBusy | Cause::PhysicalWriterBusy => Some(Self::ScreenContention),
            Cause::FrontChanged
            | Cause::TurnChanged
            | Cause::TurnUnknown
            | Cause::PaneMoved
            | Cause::OwnerRefused => Some(Self::OwnerChange),
            Cause::PaneUnavailable
            | Cause::SourceAuthorityBusy
            | Cause::TranscriptUnavailable
            | Cause::ComposerUnread
            | Cause::NotBusy
            | Cause::NotSteerable
            | Cause::BufferUnavailable
            | Cause::LedgerUnavailable
            | Cause::IdleUnobserved => Some(Self::ScreenMissing),
            Cause::CustodyRetry
            | Cause::BootstrapWaiting
            | Cause::WriterBoot
            | Cause::RemotePlacement
            | Cause::ProviderUnsupported
            | Cause::InvalidPrompt
            | Cause::OutputNotReady
            | Cause::DeadBoundReobserve
            | Cause::DeadBoundRetry
            | Cause::PendingUnplaced
            | Cause::PendingUnstarted
            | Cause::PendingUnproven
            | Cause::OwnLaunchTimeout
            | Cause::StartFailed
            | Cause::TargetChanged
            | Cause::RootRecoveryHeld
            | Cause::EffortContinuationBarrier
            | Cause::DecisionClosed
            | Cause::DecisionNotApproved
            | Cause::DecisionStoreUnavailable
            | Cause::FrameMismatch
            | Cause::LaunchNotOwned
            | Cause::TurnRunning
            | Cause::AcpSetup
            | Cause::Other => None,
        }
    }
}

pub fn restart_held(shared: &SharedData, channel: ChannelId) -> bool {
    shared.restart_held(channel)
}

#[cfg(unix)]
pub fn owed_notice(
    shared: &SharedData,
    channel: ChannelId,
    error: super::refusal::Refusal,
) -> Option<Hold> {
    match error {
        super::refusal::Refusal::BeforeKey(super::refusal::Cause::WriterBoot) => {
            restart_held(shared, channel).then_some(Hold::RestartRecovery)
        }
        _ => Hold::from_refusal(error),
    }
}

#[cfg(unix)]
pub async fn handoff_held(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    front: &super::drive::Front,
    hold: Hold,
) {
    let handle = shared.mailbox(channel);
    let expected = (
        front.0.clone(),
        front.1.message_id,
        front.1.queued_generation,
    );
    let followers = handle
        .v2_request(move |slot| {
            let owner = slot.as_ref().ok_or("V2 not adopted")?;
            Ok(match owner.front() {
                Some(current)
                    if current.0 == expected.0
                        && current.1.message_id == expected.1
                        && current.1.queued_generation == expected.2 =>
                {
                    owner.followers()
                }
                _ => Vec::new(),
            })
        })
        .await
        .unwrap_or_default();
    for item in std::iter::once(front.1.clone()).chain(followers) {
        let ticket = if item.message_id == front.1.message_id {
            front.0.as_deref().map(AdmissionTicket::stored)
        } else {
            Some(discord_ticket(
                provider,
                channel,
                item.message_id,
                &item.source_message_ids,
            ))
        };
        if let Some(ticket) = ticket {
            let original = Original::with_ticket(item, ticket);
            held_once(shared, &handle, channel, &original, hold).await;
        }
    }
}

#[cfg(any(test, feature = "test-support"))]
pub async fn held(
    shared: &SharedData,
    handle: &ChannelMailboxHandle,
    channel: ChannelId,
    original: &Original,
    hold: Hold,
) -> bool {
    held_once(shared, handle, channel, original, hold).await
}

#[cfg(any(unix, test, feature = "test-support"))]
async fn held_once(
    shared: &SharedData,
    handle: &ChannelMailboxHandle,
    channel: ChannelId,
    original: &Original,
    hold: Hold,
) -> bool {
    let (ticket, item) = (original.ticket.as_str().to_string(), original.item.clone());
    let claimed = handle
        .v2_request(move |slot| {
            slot.as_mut()
                .ok_or("V2 not adopted")?
                .claim_queue_notice(&ticket, &item)
        })
        .await;
    if claimed != Ok(true) {
        return false;
    }
    use crate::domain::outbound::intent::direct_intent;
    let message = MessageId::new(original.item.message_id);
    #[cfg(unix)]
    let choice = crate::services::chat::session_choice::waiting(shared, channel.get())
        .await
        .ok()
        .flatten();
    #[cfg(not(unix))]
    let choice = None::<(String, Option<u64>)>;
    let (text, recipient) = choice.unwrap_or_else(|| (hold.notice(), None));
    let (text, title) = waiting_message("전달 대기", text, recipient);
    let mut notice = direct_intent(channel, &text, true);
    if let Some(title) = title {
        notice = notice.notice(title);
    }
    notice.reference = Some((channel, message));
    shared.deliver(notice).await.is_ok()
}

#[derive(Clone)]
pub struct Original {
    pub item: PendingQueueItem,
    pub ticket: AdmissionTicket,
}

impl Original {
    pub fn with_ticket(item: PendingQueueItem, ticket: AdmissionTicket) -> Self {
        Self { item, ticket }
    }

    #[cfg(any(test, feature = "test-support"))]
    pub async fn admit(&self, handle: &ChannelMailboxHandle) -> Admission {
        super::admission::admit(handle, &self.item, self.ticket.clone()).await
    }

    async fn admit_first(
        self,
        handle: &ChannelMailboxHandle,
        history: bool,
        observed: Option<crate::services::turn_orchestrator::ClaimObservation>,
        custody: Option<EnqueueCustody>,
    ) -> (Intake, Option<u64>, bool, Option<InputLocation>) {
        use super::admission::AdmissionState;
        use crate::services::turn_orchestrator::queued_head::v2::source_admission::{
            AdmitError, Admitted,
        };
        let ticket = self.ticket.as_str().to_string();
        #[cfg(any(test, feature = "test-support"))]
        if let Ok(Some((entered, release))) =
            BEFORE_RESUME.try_with(|pause| pause.borrow_mut().take())
        {
            let _ = entered.send(());
            let _ = release.await;
        }
        let actor = handle.clone();
        let item = self.item;
        let result = commit_in_custody(custody, async move {
            actor
                .v2_resume_ticket_at_head(item, ticket, same_input, history, observed)
                .await
        })
        .await;
        let error = match result.unwrap_or(Err(AdmitError::Pending)) {
            Ok((admission, item, idle_head, location)) => {
                let queued = (admission == Admitted::Queued).then_some(item.queued_generation);
                return (Intake::Accepted, queued, idle_head, location);
            }
            Err(error) => error,
        };
        let status = if error.is_pending() {
            AdmissionState::Pending
        } else {
            super::admission::status(handle, &self.ticket)
                .await
                .unwrap_or(AdmissionState::Pending)
        };
        let intake = match status {
            AdmissionState::Committed => {
                return (
                    Intake::Accepted,
                    None,
                    false,
                    Some(InputLocation::Unobserved),
                );
            }
            AdmissionState::Pending => Intake::Pending(OwnerPending(self.ticket)),
            AdmissionState::Absent => match error {
                AdmitError::Unpublished(reason) => Intake::Unpublished(reason),
                AdmitError::Full => Intake::Refused(EnqueueRefusalReason::RecoveryQueueFull),
                AdmitError::DiscardedByClear => {
                    Intake::Refused(EnqueueRefusalReason::SupersededByClear)
                }
                AdmitError::ClaimedSinceObservation => {
                    Intake::Refused(EnqueueRefusalReason::ClaimedSinceObservation)
                }
                error => Intake::Rejected(error.into()),
            },
        };
        (intake, None, false, None)
    }
}

fn same_input(stored: &PendingQueueItem, offered: &PendingQueueItem) -> bool {
    stored.author_id == offered.author_id
        && stored.message_id == offered.message_id
        && stored.source_message_ids == offered.source_message_ids
        && stored.text == offered.text
}

pub async fn installed(handle: &ChannelMailboxHandle) -> Result<bool, String> {
    handle.v2_request(|owner| Ok(owner.is_some())).await
}

pub fn execution(provider: &ProviderKind, channel: u64) -> super::origin::Execution {
    use crate::services::provider_hosting::{
        ProviderSessionDriver, resolve_provider_session_selection_with_channel as select,
    };
    use crate::services::session_host::surface_policy;
    if surface_policy::uses_relay(provider, channel) {
        return super::origin::Execution::Acp;
    }
    match select(provider, true, Some(channel)).driver {
        ProviderSessionDriver::TuiHosting => super::origin::Execution::LocalTui,
        ProviderSessionDriver::LegacyPrompt => super::origin::Execution::NonTuiProvider,
    }
}

pub fn takes_start(provider: &ProviderKind, channel: u64) -> bool {
    use super::origin::{Execution, InputOrigin};
    let exec = execution(provider, channel);
    (exec == Execution::Acp || cfg!(unix) && exec == Execution::LocalTui)
        && exec.owner_takes(InputOrigin::HttpStart)
}

pub async fn command_thread(io: &TurnIo, channel: ChannelId) -> anyhow::Result<()> {
    let id = channel.get();
    if !matches!(relation(id), Relation::Child { .. })
        && with_boot_channels(|boot| boot.is_some_and(|boot| !boot.configured_binding(id)))
    {
        intake_parent_id(io, channel, true).await?;
        anyhow::ensure!(relation(id) != Relation::Unresolved, "unresolved parent");
    }
    Ok(())
}

pub async fn adopt_command(shared: &SharedData, channel: ChannelId) -> Result<bool, String> {
    if !matches!(relation(channel.get()), Relation::Child { .. }) {
        return Ok(false);
    }
    let adopted = adopt(shared, &shared.provider, channel).await;
    adopted.map_err(|why| {
        tracing::warn!(%channel, why, "command input owner unavailable");
        "입력 대기열을 열지 못했어요".into()
    })
}

pub async fn adopt(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<bool, String> {
    shared
        .mailboxes
        .with_current_mailbox(channel, |handle| async move {
            let persistence = shared.queue_persistence_context(provider);
            adopt_on(&persistence, channel, &handle).await
        })
        .await
}

async fn adopt_on(
    persistence: &QueuePersistenceContext,
    channel: ChannelId,
    handle: &ChannelMailboxHandle,
) -> Result<bool, String> {
    use super::origin::Execution::{Acp, LocalTui};
    let execution = execution(&persistence.provider, channel.get());
    if !matches!(execution, LocalTui | Acp) {
        return Ok(false);
    }
    handle.v2_ensure_channel(persistence, channel).await?;
    installed(handle).await
}

#[derive(Clone, Copy)]
pub enum IntakeSource {
    Live,
    QueuedDrain,
    RoutedWorker,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(in crate::services::chat) enum Arrival {
    Live,
    Returned(Option<u64>),
    Recovered {
        restarting: bool,
        observed: crate::services::turn_orchestrator::ClaimObservation,
    },
    Queued,
    Transfer,
}

pub async fn intake(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    request: &crate::services::cluster::intake_turn::IntakeRequest,
    uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    source: IntakeSource,
) -> Option<Intake> {
    if !takes_start(provider, request.channel_id.get()) {
        return None;
    }
    let bot = request.turn_kind.is_background_trigger()
        || shared
            .settings
            .read()
            .await
            .allowed_bot_ids
            .contains(&request.request_owner.get());
    let (durable_context, live) = match source {
        IntakeSource::Live => (false, true),
        IntakeSource::QueuedDrain => (true, false),
        IntakeSource::RoutedWorker => (
            true,
            crate::services::turn_orchestrator::retry_prompt_codec::RetryPromptContext::is_routed_live(
                request.reply_context.as_deref(),
            ),
        ),
    };
    let raw = crate::services::chat::input::input_payload::owned_original(
        request,
        bot,
        uploads,
        durable_context,
    );
    admit_raw(
        shared,
        provider,
        request.channel_id,
        &raw,
        if live { Arrival::Live } else { Arrival::Queued },
        &mut None,
    )
    .await
    .map(|(intake, _)| intake)
}

async fn admit_raw(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    raw: &Intervention,
    arrival: Arrival,
    custody: &mut Option<EnqueueCustody>,
) -> Option<(Intake, Option<InputLocation>)> {
    let commit = crate::logging::intake_stage::Span::start(raw.message_id.get(), "owner_commit");
    let admission = shared
        .mailboxes
        .with_current_mailbox(channel, |handle| async move {
            let persistence = shared.queue_persistence_context(provider);
            if !adopt_on(&persistence, channel, &handle).await? {
                let (Arrival::Queued | Arrival::Returned(None), Some(pool)) =
                    (arrival, &shared.pg_pool)
                else {
                    return Ok(None);
                };
                let selection = crate::db::agents::channel_selection(pool, channel.get())
                    .await
                    .map_err(|e| e.to_string())?;
                if selection.and_then(|(_, previous)| previous).as_ref() != Some(provider) {
                    return Ok(None);
                }
                handle.v2_ensure_channel(&persistence, channel).await?;
            }
            let message = raw.message_id.get();
            if let Arrival::Returned(resumed) = arrival
                && !crate::domain::human_input::is_discord_key(message)
            {
                let (author, text) = (raw.author_id.get(), raw.text.clone());
                let generation = handle
                    .v2_request(move |slot| {
                        let owner = slot.as_mut().ok_or("V2 not adopted")?;
                        owner.return_handed_off(message, resumed, |context, generation| {
                            let mut item = super::routine::synthetic_item(
                                message,
                                channel.get(),
                                &text,
                                author,
                                generation,
                            )?;
                            item.author_is_bot =
                                !super::origin::InputOrigin::from_context(Some(context))
                                    .is_person();
                            Ok(item)
                        })
                    })
                    .await?;
                return Ok(Some((
                    (Intake::Accepted, Some(generation), false, None),
                    handle,
                )));
            }
            let mut original = original(provider, channel, None, raw)?;
            let (history, observed) = match arrival {
                Arrival::Recovered {
                    restarting,
                    observed,
                } => (restarting, Some(observed)),
                Arrival::Transfer => (true, None),
                Arrival::Returned(Some(turn)) => {
                    original.item.resumed_from = Some(turn);
                    (true, None)
                }
                _ => (false, None),
            };
            let admitted = original
                .admit_first(&handle, history, observed, custody.take())
                .await;
            Ok(Some((admitted, handle)))
        })
        .await;
    let ((intake, queued, idle_head, location), mailbox) = match admission {
        Ok(Some(row)) => row,
        Ok(None) => {
            commit.finish("not_owned");
            return None;
        }
        Err(error) => {
            commit.finish("owner_unavailable");
            return Some((Intake::Rejected(error), None));
        }
    };
    commit.finish(match &intake {
        Intake::Accepted if idle_head => "committed_idle_head",
        Intake::Accepted if queued.is_some() => "committed_queued",
        Intake::Accepted => "already_committed",
        Intake::Pending(_) => "pending",
        Intake::Rejected(_) => "rejected",
        Intake::Unpublished(_) => "unpublished",
        Intake::Refused(_) => "refused",
    });
    if arrival == Arrival::Live
        && !raw.author_is_bot
        && intake == Intake::Accepted
        && queued.is_some()
    {
        shared.note_live_history(channel);
    }
    if intake == Intake::Accepted {
        crate::logging::intake_timing::mark(crate::logging::intake_timing::Stage::Owner);
        #[cfg(unix)]
        let (shown, next) = match arrival {
            Arrival::Live => (!restart_held(shared, channel), idle_head),
            Arrival::Recovered { restarting, .. } => {
                let stopping = shared
                    .restart
                    .restart_pending
                    .load(std::sync::atomic::Ordering::Relaxed);
                (!stopping, idle_head && !restarting)
            }
            Arrival::Queued | Arrival::Transfer | Arrival::Returned(_) => (false, false),
        };
        #[cfg(unix)]
        if let Some(generation) = queued.filter(|_| shown && super::early_pending::eligible(raw)) {
            super::early_pending::note(shared, channel, raw.message_id, generation, next).await;
        }
        if arrival != Arrival::Transfer
            && (idle_head
                || queued.is_none()
                || !super::drive::notify_follower(channel.get(), &mailbox))
        {
            shared.owner_wake(channel);
        }
    }
    Some((intake, location))
}

fn discord_ticket(
    provider: &ProviderKind,
    channel: ChannelId,
    message: u64,
    ids: &[u64],
) -> AdmissionTicket {
    let identity = json!([provider.as_str(), channel.get(), message, ids]);
    let digest = Sha256::digest(identity.to_string().as_bytes());
    AdmissionTicket::stored(&format!("discord-{}", hex::encode(&digest[..16])))
}

pub fn original(
    provider: &ProviderKind,
    channel: ChannelId,
    role: Option<u64>,
    intervention: &Intervention,
) -> Result<Original, String> {
    let claimed = NOTICE_CLAIMED.try_with(|claimed| *claimed).unwrap_or(false);
    let item = intervention.pending_queue_item(channel, role, claimed);
    let ids = &item.source_message_ids;
    if ids
        .iter()
        .any(|id| !crate::services::tui_input::input_key::is_discord_key(*id))
    {
        return Err("synthetic input requires its caller's stored admission ticket".into());
    }
    let ticket = discord_ticket(provider, channel, item.message_id, ids);
    Ok(Original::with_ticket(item, ticket))
}

pub async fn enqueue(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    intervention: &Intervention,
) -> Option<MailboxEnqueueOutcome> {
    enqueue_ordered(
        shared,
        provider,
        channel,
        intervention,
        Arrival::Queued,
        &mut None,
    )
    .await
}

pub(in crate::services::chat) async fn enqueue_ordered(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    intervention: &Intervention,
    arrival: Arrival,
    custody: &mut Option<EnqueueCustody>,
) -> Option<MailboxEnqueueOutcome> {
    let (intake, location) =
        admit_raw(shared, provider, channel, intervention, arrival, custody).await?;
    let owner_pending = matches!(intake, Intake::Pending(_));
    let (enqueued, refusal_reason, persistence_error) = match intake {
        Intake::Accepted => match location {
            None => (true, None, None),
            Some(InputLocation::Queued) => (
                false,
                Some(EnqueueRefusalReason::SourceIdAlreadyQueued),
                None,
            ),
            Some(_) => (
                false,
                Some(EnqueueRefusalReason::ClaimedSinceObservation),
                None,
            ),
        },
        Intake::Pending(pending) => (false, None, Some(pending.to_string())),
        Intake::Rejected(reason) | Intake::Unpublished(reason) => (false, None, Some(reason)),
        Intake::Refused(reason) => (false, Some(reason), None),
    };
    Some(MailboxEnqueueOutcome {
        enqueued,
        merged: false,
        refusal_reason,
        persistence_error,
        owner_pending,
    })
}

fn bot_removed(provider: &ProviderKind) -> bool {
    crate::config_live_reload::current().is_some_and(|config| {
        let names = crate::services::chat::agentdesk_config::agent_bot_names(&config);
        !config.discord.bots.iter().any(|(name, bot)| {
            let configured = bot
                .provider
                .as_deref()
                .and_then(ProviderKind::from_str)
                .unwrap_or(ProviderKind::Claude);
            names.contains(name) && configured == *provider
        })
    })
}

impl SharedData {
    pub(in crate::services::chat) async fn accepts_input(&self, input: &Intervention) -> bool {
        self.accepts_author(input.author_id.get(), input.author_is_bot)
            .await
    }

    pub async fn accepts_command(
        &self,
        author: crate::domain::ids::UserId,
        author_is_bot: bool,
    ) -> bool {
        let driver =
            author_is_bot && matches!(crate::config::test_instance::current(), Ok(Some(_)));
        self.accepts_author(author.get(), driver).await
    }

    async fn accepts_author(&self, id: u64, bot: bool) -> bool {
        let auth = self.settings.read().await;
        if bot {
            auth.allowed_bot_ids.contains(&id)
        } else {
            crate::services::chat::settings::user_is_authorized(&auth, id)
        }
    }

    fn switch_receiver(&self, channel: ChannelId) -> Option<ProviderKind> {
        use crate::services::channel_roles::config_projection::{
            channel_name, known_thread_parent,
        };
        use crate::services::chat::settings::direct_role_binding;
        let parent = known_thread_parent(channel).unwrap_or(channel.get());
        direct_role_binding(ChannelId::new(parent), channel_name(parent).as_deref())?.provider
    }

    pub async fn transfer_waiting(&self, channel: ChannelId) -> Result<bool, Error> {
        self.advance_switch(channel, false).await
    }

    pub async fn resume_switches(&self, notified: Option<u64>) {
        let Some(pool) = &self.pg_pool else { return };
        let channels = match notified {
            Some(id) => vec![ChannelId::new(id)],
            None => match crate::db::agents::switching_channels(pool).await {
                Ok(ids) => ids.iter().filter_map(|id| id.parse().ok()).collect(),
                Err(error) => {
                    tracing::warn!(%error, "channel selection unavailable");
                    return;
                }
            },
        };
        for channel in channels {
            let _ = self.advance_switch(channel, true).await;
        }
    }

    async fn advance_switch(&self, channel: ChannelId, notice: bool) -> Result<bool, Error> {
        use crate::logging::observation::{Change, Observations};
        use std::sync::LazyLock;
        static DELAYS: LazyLock<Observations<ChannelId, String>> = LazyLock::new(Default::default);
        let mut delay = None;
        let mut refresh_error = None;
        let mut wake = None;
        #[cfg(unix)]
        let mut left = None;
        let result: Result<bool, Error> = async {
            use crate::db::agents::{
                answering_beyond as answering, channel_selection, channel_snapshot,
                finish_switch_with_background, retire_transferred, selection_from,
            };
            use crate::services::channel_roles::config_projection::remember_thread_parent;
            let Some(pool) = &self.pg_pool else {
                return Ok(false);
            };
            use crate::db::agents::{channel_owners_on, channel_switchable};
            if channel_switchable(&[], None) == Some(false) {
                return Ok(false);
            }
            let state = channel_snapshot(pool, channel.get()).await?;
            let Some((next, prior)) = selection_from(&state)? else {
                return Ok(false);
            };
            if let Some(parent) = state["parent"].as_u64().filter(|id| *id != 0) {
                remember_thread_parent(channel, ChannelId::new(parent));
            }
            let parent = state["parent"].as_u64().unwrap_or(channel.get());
            if channel_switchable(&channel_owners_on(pool, parent).await?, None) == Some(false) {
                delay = prior.is_some().then_some("channel_not_switchable");
                return Ok(false);
            }
            let receiver = self.switch_receiver(channel);
            let owned = || {
                receiver.as_ref().is_some_and(|p| {
                    matches!(
                        crate::services::tui_o::ownership::gate(p.as_str()).current(),
                        GatewayOwnership::Owned { .. }
                    )
                })
            };
            let refresh = || async {
                use crate::services::chat::recovery::boot::owner_execution::read_switch_mode;
                read_switch_mode(pool, channel.get())
                    .await
                    .map_err(|e| e.reason)?;
                Ok::<_, Error>(
                    channel_selection(pool, channel.get()).await? == Some((next.clone(), None)),
                )
            };
            if notice && prior.is_none() && next == self.provider {
                if self
                    .observed_mailbox(channel)
                    .await
                    .map_err(|_| "target queue unavailable")?
                    .is_some_and(|s| s.holds_input())
                    && refresh().await?
                {
                    let target = self.channel_runtime(channel, &next).await?;
                    crate::services::chat::queue_dispatch::kickoff::wake_owner(
                        &target.shared,
                        &next,
                        channel,
                    )
                    .await;
                }
                return Ok(false);
            }
            let previous = prior.clone().unwrap_or_else(|| self.provider.clone());
            if previous == next {
                return Ok(false);
            }
            let Some(_intakes) = self.dispatch.live_intakes.transfer(channel).await else {
                return Ok(false);
            };
            let remote = prior.is_some() && !owned();
            if remote && (!notice || receiver.as_ref().is_none_or(|p| p == &self.provider)) {
                delay = Some("receiver_not_owned");
            }
            if notice && prior.is_some() && (remote || receiver.as_ref() != Some(&self.provider)) {
                return Ok(false);
            }
            if prior.is_none() || remote {
                let waiting = self
                    .observed_mailbox(channel)
                    .await
                    .map_err(|_| "previous queue unavailable")?
                    .is_some_and(|s| s.holds_input());
                if !waiting {
                    return Ok(remote);
                }
            }
            use crate::services::turn_orchestrator::pending_queue_item_to_intervention;
            let runtime = self.channel_runtime(channel, &next).await?;
            let target = runtime.shared.clone();
            let departing = match self.channel_runtime(channel, &previous).await {
                Ok(runtime) => runtime,
                Err(_) if prior.is_some() && !remote && owned() && bot_removed(&previous) => {
                    crate::db::agents::finish_switch(pool, channel.get(), &previous, &next).await?;
                    if refresh().await? {
                        wake = Some(target);
                    }
                    return Ok(false);
                }
                Err(error) => return Err(error),
            };
            let source = departing.shared.clone();
            let lock = source.session_transition_locks.lock(channel);
            let _serial = lock.lock().await;
            if channel_selection(pool, channel.get()).await? != Some((next.clone(), prior.clone()))
            {
                return Ok(false);
            }
            use crate::services::chat::queue::waiting_inputs::load_waiting_queue;
            let mailbox = load_waiting_queue(&source, &previous, channel).await?;
            loop {
                let (claimed, cancelled) = mailbox
                    .v2_request(move |slot| {
                        let Some(q) = slot.as_mut() else {
                            return Ok((None, false));
                        };
                        let pending = q.effort_blocks(None);
                        Ok((q.claim_transfer()?, pending && !q.effort_blocks(None)))
                    })
                    .await?;
                if cancelled {
                    let notice =
                        "AI를 바꿔서 추론 강도 변경 때 멈춘 답변을 자동으로 이어 쓰지 않아요.";
                    let _ = source.say(channel, notice, false).await;
                }
                let Some((front, number)) = claimed else {
                    break;
                };
                let raw = pending_queue_item_to_intervention(
                    front.1.clone(),
                    std::time::SystemTime::now(),
                    std::time::Instant::now(),
                );
                let allowed = target.accepts_input(&raw).await;
                let id = raw.message_id.get();
                let moved = if allowed {
                    let intake =
                        admit_raw(&target, &next, channel, &raw, Arrival::Transfer, &mut None)
                            .await;
                    let blocked = match intake.map(|(result, _)| result) {
                        Some(Intake::Accepted) => {
                            retire_transferred(pool, channel.get(), previous.as_str(), id)
                                .await
                                .err()
                                .map(|_| "source_retirement_failed")
                        }
                        Some(Intake::Pending(_)) => Some("target_pending"),
                        Some(Intake::Refused(_)) => Some("target_refused"),
                        Some(Intake::Rejected(_)) => Some("target_rejected"),
                        Some(Intake::Unpublished(_)) => Some("target_unpublished"),
                        None => Some("target_not_managed"),
                    };
                    delay = blocked.or(delay);
                    blocked.is_none()
                } else {
                    false
                };
                if moved && prior.is_none() {
                    wake.get_or_insert_with(|| target.clone());
                }
                mailbox
                    .v2_request(move |slot| {
                        let owner = slot.as_mut().ok_or("queue unavailable")?;
                        let result = if !allowed {
                            owner.cancel_claimed_locally((&front, number), 0)
                        } else if moved {
                            owner.transfer_claimed((&front, number))
                        } else {
                            if owner.owns_claim(&front, number) {
                                owner.hold_front(&front)?;
                            }
                            return Ok(());
                        };
                        result.map_err(|e| format!("{e:?}"))
                    })
                    .await?;
                if !allowed {
                    crate::services::chat::settle_v2_drops(
                        Some(pool),
                        &mailbox,
                        previous.as_str(),
                        channel,
                    )
                    .await;
                    let _ = source
                        .lifecycle_notice(
                            channel,
                            Some(MessageId::new(id)),
                            "새 AI에 글을 보낼 권한이 없어 이 글을 대기열에서 취소했어요.",
                            format!("channel-ai-{id}"),
                            "transfer-denied".into(),
                            None,
                        )
                        .await;
                } else if !moved {
                    return Ok(false);
                }
            }
            let snapshot = mailbox
                .try_snapshot()
                .await
                .map_err(|_| "previous queue unavailable")?;
            let left_background =
                crate::services::chat::agy_delivery::autonomous::answer_left_background(
                    channel.get(),
                    previous.as_str(),
                );
            let answered = if left_background {
                let absorbed = snapshot.active_absorbed_source_ids.iter();
                let inputs = snapshot.active_user_message_id.iter().chain(absorbed);
                inputs.map(|id| id.get().to_string()).collect()
            } else {
                Vec::new()
            };
            if snapshot.holds_input() {
                delay = Some("source_queue_busy");
            } else if snapshot.cancel_token.is_some()
                && !snapshot.active_turn_kind.is_background()
                && !left_background
            {
                delay = Some("source_turn_running");
            } else if answering(pool, channel.get(), previous.as_str(), &answered).await? {
                delay = Some("source_answer_pending");
            } else {
                if prior.is_some() && owned() && !remote {
                    #[cfg(unix)]
                    if let Err(error) = runtime.leave_terminal(channel).await {
                        tracing::warn!(%channel, %error, "returning AI terminal not closed");
                    }
                    finish_switch_with_background(
                        pool,
                        channel.get(),
                        &previous,
                        &next,
                        snapshot.cancel_token.is_some(),
                    )
                    .await?;
                    #[cfg(unix)]
                    {
                        left = Some(departing);
                    }
                }
                match refresh().await {
                    Ok(false) => {
                        delay.get_or_insert("selection_changed");
                        return Ok(prior.is_some() && !notice);
                    }
                    Err(error) => refresh_error = Some(format!("mode_refresh_failed: {error}")),
                    Ok(true) => {}
                }
                wake = Some(target);
            }
            Ok(false)
        }
        .await;
        let reason = result
            .as_ref()
            .err()
            .map(ToString::to_string)
            .or(refresh_error)
            .or_else(|| delay.map(str::to_owned));
        if let Some(reason) = reason {
            if DELAYS.record(channel, reason.clone()) != Change::Repeated {
                tracing::warn!(%channel, %reason, "queued channel transfer deferred");
            }
        } else if wake.is_some() {
            DELAYS.record(channel, String::new());
        }
        #[cfg(unix)]
        if let Some(departed) = left {
            departed.close_departed_terminal(channel);
        }
        if let Some(target) = &wake {
            target.owner_wake(channel);
        }
        if result? && let Some(pool) = &self.pg_pool {
            crate::db::agents::wake_switch_receiver(pool, channel.get()).await?;
        }
        Ok(wake.is_some())
    }
}
