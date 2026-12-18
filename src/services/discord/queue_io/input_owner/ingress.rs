//! Raw custody at the existing ingress seams; an installed actor owns admission, never a callback.
#[cfg(any(test, feature = "test-support"))]
use super::admission::Admission;
use super::admission::AdmissionTicket;
use crate::services::cluster::intake_turn::IntakeExecution;
use crate::services::discord::{Intervention, MailboxEnqueueOutcome, SharedData};
use crate::services::provider::ProviderKind;
use crate::services::tui_o::ownership::{GatewayOwnership, OwnershipGate};
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem};
use poise::serenity_prelude::{ChannelId, MessageId};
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

    pub(in crate::services::discord::queue_io) async fn release(self) {
        if let Err(error) = self.transaction.rollback().await {
            tracing::warn!(%error, "could not release writer custody transaction");
        }
    }
}

pub(in crate::services::discord::queue_io) async fn commit_in_custody<T: Send + 'static>(
    custody: Option<EnqueueCustody>,
    write: impl std::future::Future<Output = T> + Send + 'static,
) -> Result<T, tokio::sync::oneshot::error::RecvError> {
    let Some(tx) = custody else {
        return Ok(write.await);
    };
    let (reply, done) = tokio::sync::oneshot::channel();
    drop(crate::services::discord::task_supervisor::spawn_observed(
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

tokio::task_local! { static EXISTING_RETRY: bool; static NOTICE_CLAIMED: bool; }
#[cfg(any(test, feature = "test-support"))]
#[path = "ingress_hook_test_support.rs"]
mod ingress_hook_tests;
#[cfg(any(test, feature = "test-support"))]
pub use ingress_hook_tests::{ADOPTS, BEFORE_RESUME, DEFAULT_ADOPTION};

/// Whether a local TUI channel's seams adopt its queue: always in production.
fn adopts() -> bool {
    #[cfg(any(test, feature = "test-support"))]
    if let Some(enabled) = ingress_hook_tests::adoption_override() {
        return enabled;
    }
    true
}

pub async fn existing_retry<F: std::future::Future>(future: F) -> F::Output {
    EXISTING_RETRY.scope(true, future).await
}

/// Admits originals inside `future` with their queue notice already claimed when `claimed`:
/// this bot's notice reply to the message is already in the channel.
pub async fn notice_claimed<F: std::future::Future>(claimed: bool, future: F) -> F::Output {
    NOTICE_CLAIMED.scope(claimed, future).await
}

/// The one Pending contract; code, tests and the report state it in these words.
const PENDING_CONTRACT: &str = "Pending은 Accepted·Consumed·재접수 가능한 일반 오류가 아니다. 재호출·복구에서 원 입력과 identity를 유지한다.";

/// The owner has not confirmed this ticket's admission; see [`PENDING_CONTRACT`].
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

/// What an ingress seam got from the owner; Pending is its own case, never an acceptance or refusal.
#[derive(Debug, PartialEq, Eq)]
pub enum Intake {
    Accepted,
    Pending(OwnerPending),
    Rejected(String),
}

type Error = Box<dyn std::error::Error + Send + Sync>;

impl Intake {
    /// A live arrival: Pending stays typed and keeps the checkpoint, so catch-up re-enters the
    /// same message under the same derived ticket.
    pub fn live(self) -> Result<IntakeExecution, Error> {
        match self {
            Self::Accepted => Ok(IntakeExecution::Executed),
            Self::Pending(pending) => Err(Box::new(pending)),
            Self::Rejected(reason) => Err(reason.into()),
        }
    }

    /// A claimed worker row: Pending holds the row's custody unsettled; it is not a failure.
    pub fn worker(self) -> Result<IntakeExecution, Error> {
        match self {
            Self::Accepted => Ok(IntakeExecution::Executed),
            Self::Pending(_) => Ok(IntakeExecution::Deferred),
            Self::Rejected(reason) => Err(reason.into()),
        }
    }
}

/// Why an arrival waits in the queue instead of joining the running input; only these notify.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Hold {
    #[cfg(any(unix, test, feature = "test-support"))]
    SessionSwitch,
    #[cfg(any(unix, test, feature = "test-support"))]
    RestartRecovery,
    #[cfg(any(unix, test, feature = "test-support"))]
    Uploads,
    #[cfg(any(unix, test, feature = "test-support"))]
    ScreenMissing,
    #[cfg(any(unix, test, feature = "test-support"))]
    Modal,
    #[cfg(any(unix, test, feature = "test-support"))]
    ScreenContention,
    #[cfg(any(unix, test, feature = "test-support"))]
    OwnerChange,
    /// A dialog, such as a permission prompt, covers the composer until someone answers it.
    #[cfg(any(unix, test, feature = "test-support"))]
    Dialog,
    #[cfg(any(unix, test, feature = "test-support"))]
    Draft,
}

pub const TRANSIENT_HELD: &str = "NotSent(\"intake_transient_held\")";

const QUEUE_NOTICE: &str = "큐에 들어갔습니다";
const DIALOG_NOTICE: &str = "큐에 들어갔습니다 · 승인 창 응답 대기";

impl Hold {
    #[cfg(any(test, feature = "test-support"))]
    pub const ALL: [Self; 9] = [
        Self::SessionSwitch,
        Self::RestartRecovery,
        Self::Uploads,
        Self::ScreenMissing,
        Self::Modal,
        Self::ScreenContention,
        Self::OwnerChange,
        Self::Dialog,
        Self::Draft,
    ];

    pub fn notice(self) -> String {
        match self {
            #[cfg(any(unix, test, feature = "test-support"))]
            Self::Dialog => DIALOG_NOTICE.into(),
            _ => QUEUE_NOTICE.into(),
        }
    }

    pub fn waits_for_person(self) -> bool {
        #[cfg(any(unix, test, feature = "test-support"))]
        return matches!(self, Self::Dialog | Self::Modal | Self::Draft);
        #[cfg(not(any(unix, test, feature = "test-support")))]
        false
    }

    /// Whether a posted text is a hold notice, whatever hold posted it.
    pub fn is_notice(text: &str) -> bool {
        [QUEUE_NOTICE, DIALOG_NOTICE].contains(&text.trim())
    }

    /// Only a refusal proven to precede any content can owe a queue-hold notice.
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
            Cause::DraftUnproven => Some(Self::Draft),
            Cause::Dialog => Some(Self::Dialog),
            Cause::Modal => Some(Self::Modal),
            Cause::WriterBusy | Cause::PhysicalWriterBusy => Some(Self::ScreenContention),
            Cause::FrontChanged
            | Cause::TurnMode
            | Cause::TurnChanged
            | Cause::TurnReroute
            | Cause::TurnUnknown
            | Cause::PaneMoved
            | Cause::OwnerRefused => Some(Self::OwnerChange),
            Cause::PaneUnavailable
            | Cause::SourceAuthorityBusy
            | Cause::TranscriptUnavailable
            | Cause::ComposerUnread
            | Cause::NotBusy
            | Cause::NotSteerable
            | Cause::CopyMode
            | Cause::BufferUnavailable
            | Cause::LedgerUnavailable
            | Cause::PriorPending
            | Cause::IdleUnobserved => Some(Self::ScreenMissing),
            Cause::CustodyRetry
            | Cause::StartWaiting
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
            | Cause::ClaudeHandoffHeld
            | Cause::EffortContinuationBarrier
            | Cause::HandoffNotReady
            | Cause::DecisionClosed
            | Cause::DecisionNotApproved
            | Cause::DecisionStoreUnavailable
            | Cause::FrameMismatch
            | Cause::LaunchNotOwned
            | Cause::Other => None,
        }
    }
}

pub fn restart_held(shared: &SharedData, channel: ChannelId) -> bool {
    use std::sync::atomic::Ordering::Relaxed;
    shared.channel_restart_recovery_pending(channel) || shared.restart.restart_pending.load(Relaxed)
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

pub const NOTICE_GRACE: std::time::Duration = std::time::Duration::from_secs(10);

/// A real handoff refused this front: notify each still-unattempted original in its merged unit.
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

/// Exercises the production notice claim for direct hold checks.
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
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return false;
    };
    crate::services::discord::discord_io::rate_limit_wait(shared, channel).await;
    let message = MessageId::new(original.item.message_id);
    let send = crate::services::discord::http::send_channel_message_with_reference;
    send(&http, channel, &hold.notice(), channel, message)
        .await
        .is_ok()
}

/// The caller keeps this exact original and ticket across Pending and restart.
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
        &self,
        handle: &ChannelMailboxHandle,
        history: bool,
        custody: Option<EnqueueCustody>,
    ) -> (Intake, bool, bool) {
        use super::admission::AdmissionState;
        use crate::services::turn_orchestrator::queued_head::v2::source_admission::Admitted;
        let ticket = self.ticket.as_str().to_string();
        #[cfg(any(test, feature = "test-support"))]
        if let Ok(Some((entered, release))) =
            BEFORE_RESUME.try_with(|pause| pause.borrow_mut().take())
        {
            let _ = entered.send(());
            let _ = release.await;
        }
        let actor = handle.clone();
        let item = self.item.clone();
        let result = commit_in_custody(custody, async move {
            actor
                .v2_resume_ticket_at_head(item, ticket, same_input, history)
                .await
        })
        .await;
        let Ok(result) = result else {
            return (
                Intake::Pending(OwnerPending(self.ticket.clone())),
                false,
                false,
            );
        };
        match result {
            Ok((admission, _, idle_head)) => (
                Intake::Accepted,
                admission != Admitted::Duplicate,
                idle_head,
            ),
            Err(error) if error.is_pending() => (
                Intake::Pending(OwnerPending(self.ticket.clone())),
                false,
                false,
            ),
            Err(error) => {
                let committed = super::admission::status(handle, &self.ticket)
                    .await
                    .is_ok_and(|state| state == AdmissionState::Committed);
                if committed {
                    (Intake::Accepted, false, false)
                } else {
                    (Intake::Rejected(error.into()), false, false)
                }
            }
        }
    }
}

/// A re-entry of the same message, however its route re-rendered it, against the stored original.
fn same_input(stored: &PendingQueueItem, offered: &PendingQueueItem) -> bool {
    stored.author_id == offered.author_id
        && stored.message_id == offered.message_id
        && stored.source_message_ids == offered.source_message_ids
        && stored.text == offered.text
}

pub async fn installed(handle: &ChannelMailboxHandle) -> Result<bool, String> {
    handle.v2_request(|owner| Ok(owner.is_some())).await
}

/// How this node runs the channel's turns: a Claude or Codex channel whose hosting resolves to
/// the TUI is a local TUI target; any other runs its own path.
pub fn execution(provider: &ProviderKind, channel: u64) -> super::origin::Execution {
    use crate::services::provider_hosting::{
        ProviderSessionDriver, resolve_provider_session_selection_with_channel as select,
    };
    let tui = matches!(provider, ProviderKind::Claude | ProviderKind::Codex)
        && select(provider, true, Some(channel)).driver == ProviderSessionDriver::TuiHosting;
    match tui {
        true => super::origin::Execution::LocalTui,
        false => super::origin::Execution::NonTuiProvider,
    }
}

/// Whether this node's owner takes a start on the channel's target; it reads that target only.
pub fn takes_start(provider: &ProviderKind, channel: u64) -> bool {
    use super::origin::InputOrigin;
    cfg!(unix) && adopts() && execution(provider, channel).owner_takes(InputOrigin::HttpStart)
}

/// Adopts a local TUI channel's queue file in one actor turn; whether an owner then holds it.
pub async fn adopt(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Result<bool, String> {
    shared
        .mailboxes
        .with_current_mailbox(channel, |handle| async move {
            adopt_on(shared, provider, channel, &handle).await
        })
        .await
}

async fn adopt_on(
    shared: &SharedData,
    provider: &ProviderKind,
    channel: ChannelId,
    handle: &ChannelMailboxHandle,
) -> Result<bool, String> {
    let local = execution(provider, channel.get()) == super::origin::Execution::LocalTui;
    if cfg!(unix) && adopts() && local {
        let persistence = crate::services::discord::queue_dispatch::persistence_context(
            shared, provider, channel,
        );
        handle.v2_ensure_channel(&persistence, channel).await?;
    }
    installed(handle).await
}

/// Whether the owner takes a start on this target; it reads only and never adopts or admits.
pub(crate) async fn owner_will_take(
    handle: &ChannelMailboxHandle,
    execution: super::origin::Execution,
    origin: super::origin::InputOrigin,
) -> Result<bool, String> {
    Ok(execution.owner_takes(origin) && installed(handle).await?)
}

/// Local arrivals carry raw reply context. Drains and remote deliveries carry encoded context.
#[derive(Clone, Copy)]
pub enum IntakeSource {
    Live,
    QueuedDrain,
    RoutedWorker,
}

/// The live and worker seam: the owner admits the exact original, never a callback.
pub async fn intake(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    request: &crate::services::cluster::intake_turn::IntakeRequest,
    uploads: crate::services::cluster::attachment_transfer::uploads::PendingUploads,
    source: IntakeSource,
) -> Option<Intake> {
    if EXISTING_RETRY.try_with(|value| *value).unwrap_or(false) {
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
    let raw = (shared.router_ports.owned_original)(request, bot, uploads, durable_context);
    admit_raw(
        shared,
        provider,
        request.channel_id,
        &raw,
        live,
        false,
        &mut None,
    )
    .await
}

async fn admit_raw(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    raw: &Intervention,
    live: bool,
    history: bool,
    custody: &mut Option<EnqueueCustody>,
) -> Option<Intake> {
    let commit = crate::logging::intake_stage::Span::start(raw.message_id.get(), "owner_commit");
    let admission = shared
        .mailboxes
        .with_current_mailbox(channel, |handle| async move {
            if !adopt_on(shared, provider, channel, &handle).await? {
                return Ok(None);
            }
            let role = shared
                .dispatch
                .role_overrides
                .get(&channel)
                .map(|value| value.get());
            let original = original(provider, channel, role, raw)?;
            Ok(Some(
                original.admit_first(&handle, history, custody.take()).await,
            ))
        })
        .await;
    let (intake, first, idle_head) = match admission {
        Ok(Some(row)) => row,
        Ok(None) => {
            commit.finish("not_owned");
            return None;
        }
        Err(error) => {
            commit.finish("owner_unavailable");
            return Some(Intake::Rejected(error));
        }
    };
    commit.finish(match &intake {
        Intake::Accepted if first && idle_head => "committed_idle_head",
        Intake::Accepted if first => "committed_queued",
        Intake::Accepted => "already_committed",
        Intake::Pending(_) => "pending",
        Intake::Rejected(_) => "rejected",
    });
    #[cfg(not(unix))]
    let _ = (live, idle_head);
    #[cfg(unix)]
    if intake == Intake::Accepted {
        crate::logging::intake_timing::mark(crate::logging::intake_timing::Stage::Owner);
        if live
            && idle_head
            && !restart_held(shared, channel)
            && super::early_pending::eligible(raw)
        {
            super::early_pending::note(shared, channel, raw.message_id).await;
        }
        if idle_head
            || !first
            || !super::drive::enqueue_active(channel.get(), &shared.mailbox(channel))
        {
            (shared.router_ports.owner_wake)(shared, channel);
        }
    }
    Some(intake)
}

/// The ticket a Discord original derives from its provider, channel and sources, so every
/// re-entry of the same message, after Pending or a restart, names the same admission.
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

/// Copies the queue's provenance, including per-source cancellation and routing rights.
pub fn original(
    provider: &ProviderKind,
    channel: ChannelId,
    role: Option<u64>,
    intervention: &Intervention,
) -> Result<Original, String> {
    let ids: Vec<_> = if intervention.source_message_ids.is_empty() {
        vec![intervention.message_id.get()]
    } else {
        intervention
            .source_message_ids
            .iter()
            .map(|id| id.get())
            .collect()
    };
    if ids
        .iter()
        .any(|id| !crate::services::tui_input::input_key::is_discord_key(*id))
    {
        return Err("synthetic input requires its caller's stored admission ticket".into());
    }
    let generations: Vec<_> = intervention.source_message_queued_generations().into_iter().map(|source| json!({
        "message_id":source.message_id.get(), "queued_generation":source.queued_generation,
        "enqueued_at_epoch_us":source.enqueued_at_epoch_us,"preserve_on_cancel":source.preserve_on_cancel,
        "route":source.route,"origin":source.origin,"origin_id":source.origin_id,
    })).collect();
    let segments: Vec<_> = intervention
        .source_text_segments()
        .into_iter()
        .map(|source| {
            json!({
                "message_id":source.message_id.get(),"text":source.text,
            })
        })
        .collect();
    let ticket = discord_ticket(provider, channel, intervention.message_id.get(), &ids);
    let age = u64::try_from(intervention.created_at.elapsed().as_millis()).unwrap_or(u64::MAX);
    let now = u64::try_from(
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_err(|error| error.to_string())?
            .as_millis(),
    )
    .unwrap_or(u64::MAX);
    let item = serde_json::from_value(json!({
        "author_id":intervention.author_id.get(),"author_is_bot":intervention.author_is_bot,
        "message_id":intervention.message_id.get(),"queued_generation":intervention.queued_generation,
        "queue_notice_claimed":NOTICE_CLAIMED.try_with(|claimed| *claimed).unwrap_or(false),
        "created_at_wall_time_ms":now.saturating_sub(age),
        "source_message_ids":ids,"source_message_queued_generations":generations,
        "source_text_segments": if segments.len()>1 {segments} else {vec![]},
        "text":intervention.text,"reply_context":intervention.reply_context,
        "has_reply_boundary":intervention.has_reply_boundary,"merge_consecutive":intervention.merge_consecutive,
        "pending_uploads":intervention.pending_uploads,
        "channel_id":channel.get(),"override_channel_id":role,
    })).map_err(|error| error.to_string())?;
    Ok(Original::with_ticket(item, ticket))
}

/// The common queue seam: Pending keeps the [`OwnerPending`] text as its error and sets
/// `owner_pending`; every caller keeps its custody on it and re-enters the same ticket.
pub async fn enqueue(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    intervention: &Intervention,
) -> Option<MailboxEnqueueOutcome> {
    enqueue_ordered(shared, provider, channel, intervention, false, &mut None).await
}

pub(in crate::services::discord::queue_io) async fn enqueue_ordered(
    shared: &std::sync::Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
    intervention: &Intervention,
    history: bool,
    custody: &mut Option<EnqueueCustody>,
) -> Option<MailboxEnqueueOutcome> {
    let intake = admit_raw(
        shared,
        provider,
        channel,
        intervention,
        false,
        history,
        custody,
    )
    .await?;
    let owner_pending = matches!(intake, Intake::Pending(_));
    let (enqueued, persistence_error) = match intake {
        Intake::Accepted => (true, None),
        Intake::Pending(pending) => (false, Some(pending.to_string())),
        Intake::Rejected(reason) => (false, Some(reason)),
    };
    Some(MailboxEnqueueOutcome {
        enqueued,
        merged: false,
        refusal_reason: None,
        persistence_error,
        owner_pending,
    })
}
