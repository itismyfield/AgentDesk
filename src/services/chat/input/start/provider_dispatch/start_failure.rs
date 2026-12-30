use super::super::turn_lifecycle::token_released;
use super::owner_input::OwnerTurn;
use super::*;
use crate::db::turns::TerminalOutcome;
use crate::services::chat::queue::input_owner::drive::{Front, FrontClaim};
use crate::services::chat::queue::input_owner::held_watch;
use crate::services::chat::queue::input_owner::origin::InputOrigin;
use crate::services::chat::queue::input_owner::refusal::{
    Attempt, Cause, Failure as EffectFailure, NoKey, Refusal,
};
use crate::services::claude::hosted_turn::retry_probe::{CauseRead, Probe, RetryObservation};
use crate::services::claude_tui::busy_inject::Screen;
use crate::services::message_outbox::recovery_refusal;
use crate::services::turn_orchestrator::{ChannelMailboxHandle, PendingQueueItem, RetryWaitCause};

pub use crate::services::turn_orchestrator::queued_head::v2_types::StartFailureKind as Kind;
pub(in crate::services::chat) fn confirmed(refusal: &HostedRefusal) -> Option<Kind> {
    use crate::db::dispatched_sessions::hosted_execution::HostedState;
    match refusal {
        HostedRefusal::ProviderUnsupported { .. } => Some(Kind::ProviderUnsupported),
        HostedRefusal::EndpointNotLocal { .. } => Some(Kind::EndpointNotLocal),
        HostedRefusal::ExecutorNotWired => Some(Kind::ExecutorNotWired),
        HostedRefusal::HostUnconfigured => Some(Kind::HostedUnconfigured),
        HostedRefusal::HostedUnconfigured {
            state: Some(HostedState::Pending | HostedState::Bound),
        } => Some(Kind::HostedUnconfigured),
        _ => None,
    }
}
type Shared = Arc<crate::services::chat::SharedData>;

pub async fn confirmed_front(
    refusal: &HostedRefusal,
    shared: &Shared,
    channel: crate::domain::ids::ChannelId,
    origin: InputOrigin,
) -> Option<Kind> {
    use crate::services::chat::session_locator::current_row;
    use crate::services::session_host::thread_host::hosted_parent;
    if origin != InputOrigin::Discord
        || !matches!(refusal, HostedRefusal::HostedRowUnreadable { .. })
    {
        return confirmed(refusal);
    }
    hosted_parent(channel.get(), shared.provider.as_str()).ok()??;
    let pool = shared.pg_pool.as_ref()?;
    if current_row(pool, &shared.token_hash, &shared.provider, channel.get())
        .await
        .ok()?
        .is_some()
    {
        return None;
    }
    let core = shared.core.lock().await;
    (!core.sessions.contains_key(&channel)).then_some(Kind::ThreadSessionMissing)
}

pub(super) const RECOVERY_REFUSED: &str = "hosted_recovery_refused";

pub use recovery::MissingRecovery;
mod recovery {
    use std::sync::Arc;
    #[derive(Clone, Default)]
    pub struct MissingRecovery(Arc<std::sync::atomic::AtomicBool>);
    impl MissingRecovery {
        pub(in crate::services::chat::input::start::provider_dispatch) fn repaired(&self) -> bool {
            self.0.load(std::sync::atomic::Ordering::Acquire)
        }
        pub fn mark(&self) {
            self.0.store(true, std::sync::atomic::Ordering::Release);
        }
    }
}
#[derive(Clone)]
pub struct Failure {
    mailbox: ChannelMailboxHandle,
    front: Front,
    number: u64,
    members: Vec<PendingQueueItem>,
    recovery: MissingRecovery,
    notice: Arc<tokio::sync::Mutex<Option<String>>>,
}
impl Failure {
    pub fn claimed(mailbox: &ChannelMailboxHandle, claim: &FrontClaim) -> Self {
        Self {
            recovery: MissingRecovery::default(),
            notice: Arc::default(),
            mailbox: mailbox.clone(),
            front: claim.front().clone(),
            number: claim.number(),
            members: std::iter::once(claim.front().1.clone())
                .chain(claim.followers().iter().cloned())
                .collect(),
        }
    }
    pub fn owner(owner: &OwnerTurn) -> Self {
        Self::claimed(owner.mailbox(), owner.claim()).with_recovery(owner.recovery.clone())
    }
    pub fn with_recovery(mut self, recovery: MissingRecovery) -> Self {
        self.recovery = recovery;
        self
    }

    pub(super) async fn greeting_permit(
        &self,
        shared: &Shared,
        channel: crate::domain::ids::ChannelId,
        context: &serde_json::Value,
    ) -> Attempt {
        use crate::services::chat::shared_state::SeedBlocked;
        let reason = match crate::services::chat::actions::hosted_seed_permit(
            shared, channel, context,
        )
        .await
        {
            Ok(()) => return Ok(()),
            Err(SeedBlocked::Unsettled(reason)) => {
                super::owner_input::hold_start(&self.mailbox, channel, &self.front).await;
                let held = NoKey::new(Cause::RestartRecovery, reason);
                return Err(EffectFailure::veto(held));
            }
            Err(SeedBlocked::Refused(reason)) => reason,
        };
        let detail = format!("restart greeting refused: {reason}");
        let (kind, shared) = (Kind::ExecutorNotWired, Some(shared.clone()));
        self.clone()
            .commit(kind, detail, shared, channel, None)
            .await?;
        Err(EffectFailure::start_failed())
    }

    pub(super) async fn discard_recovered(
        &self,
        shared: &Shared,
        channel: crate::domain::ids::ChannelId,
        started: &Attempt,
    ) -> Result<bool, String> {
        if self.recovery.repaired()
            && let Err(error) = started
        {
            self.clone()
                .discard(Some(shared.clone()), channel, error.as_str().to_owned())
                .await?;
            return Ok(true);
        }
        Ok(false)
    }

    pub(super) async fn discard(
        self,
        shared: Option<Shared>,
        channel: crate::domain::ids::ChannelId,
        detail: String,
    ) -> Result<Option<bool>, String> {
        self.dispose(shared, channel, detail, TerminalOutcome::Completed)
            .await
    }

    pub async fn fail(
        self,
        shared: Option<Shared>,
        channel: crate::domain::ids::ChannelId,
        detail: String,
    ) -> Result<Option<bool>, String> {
        self.dispose(shared, channel, detail, TerminalOutcome::Failed)
            .await
    }

    async fn dispose(
        self,
        shared: Option<Shared>,
        channel: crate::domain::ids::ChannelId,
        detail: String,
        outcome: TerminalOutcome,
    ) -> Result<Option<bool>, String> {
        let notice = self.notice.clone();
        let mut notice = notice.lock().await;
        let anchor = crate::domain::ids::MessageId::new(self.front.1.message_id);
        let number = self.number;
        let done = self
            .mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("missing owner")?;
                if !owner.owns_claim(&self.front, self.number) {
                    return Ok(None);
                }
                let claimed = (&self.front, self.number);
                let followers = self.members.len() - 1;
                match outcome {
                    TerminalOutcome::Failed => owner.fail_claimed_locally(claimed, followers)?,
                    _ => owner.complete_claimed_locally(claimed, followers)?,
                }
                Ok(Some(true))
            })
            .await?;
        if done.is_some() {
            *notice = Some(detail);
        }
        if let Some(detail) = notice.as_deref() {
            let shared = shared.ok_or("recovery refusal notice runtime unavailable")?;
            tracing::warn!(%detail,"recovery refused");
            let message =
                "이전 대화를 이어 가지 못했어요. 글을 처리하지 못했어요. 다시 보내 주세요.";
            let correlation = recovery_refusal::CORRELATION.into();
            let event = format!("claim-{number}");
            let sent = shared
                .lifecycle_notice(
                    channel,
                    Some(anchor),
                    &message,
                    correlation,
                    event,
                    Some("시작 실패"),
                )
                .await;
            if !sent.is_ok_and(|message| message.is_some()) {
                let pool = shared
                    .pg_pool
                    .as_ref()
                    .ok_or("recovery refusal notice outbox unavailable")?;
                let id = recovery_refusal::enqueue(
                    pool,
                    shared.provider.as_str(),
                    channel,
                    anchor,
                    number,
                    &message,
                )
                .await?;
                tracing::info!(outbox_id = id, "recovery refusal reason handed to outbox");
            }
            *notice = None;
        }
        Ok(done)
    }

    pub(super) fn guard_reply(
        &self,
        reply: super::owner_input::Reply,
        token: Arc<CancelToken>,
    ) -> super::owner_input::Reply {
        let (mailbox, front, number) = (self.mailbox.clone(), self.front.clone(), self.number);
        Arc::new(move |result| {
            let front = front.clone();
            let unsent = result.as_ref().is_err_and(|error| error.proof().no_key());
            let rewinding = unsent
                && crate::services::provider::hosted_before_start::awaits_unsent_rewind(&token);
            let before_input = result.is_err()
                && (rewinding
                    || tokio::runtime::Handle::current()
                        .block_on(mailbox.v2_request(move |slot| {
                            Ok(slot
                                .as_ref()
                                .is_some_and(|owner| owner.owns_claim(&front, number)))
                        }))
                        .unwrap_or(true));
            if !before_input {
                reply(result);
            }
        })
    }
    pub async fn commit(
        self,
        kind: Kind,
        detail: String,
        shared: Option<Shared>,
        channel: crate::domain::ids::ChannelId,
        token: Option<Arc<CancelToken>>,
    ) -> Result<Option<bool>, String> {
        if self.recovery.repaired() {
            return self.discard(shared, channel, detail).await;
        }
        let mailbox = self.mailbox.clone();
        let members = self.members.clone();
        let decision = mailbox
            .v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("missing owner")?;
                if !owner.owns_claim(&self.front, self.number) {
                    return Ok(None);
                }
                tracing::warn!(channel_id=channel.get(), front_id=self.front.1.message_id,
                    stage="provider_start", error=%detail, "owner launch failed before reserve");
                owner.start_failed(&self.front, self.number, &self.members, kind, &detail)
            })
            .await?;
        if decision == Some(true)
            && let Some(shared) = shared.as_ref()
        {
            use crate::services::chat::marks::{
                TurnViewIdentity, TurnViewTarget, turn_view_owner_for_message,
            };
            let now = (std::time::SystemTime::now(), std::time::Instant::now());
            for item in members {
                let input = crate::services::turn_orchestrator::pending_queue_item_to_intervention(
                    item, now.0, now.1,
                );
                for source in input.source_message_queued_generations() {
                    shared
                        .turn_view_reconciler
                        .note_queue_marker_removed(
                            shared,
                            TurnViewTarget::intake_user_message(channel, source.message_id),
                            turn_view_owner_for_message(
                                channel,
                                source.message_id,
                                source.queued_generation,
                            ),
                            TurnViewIdentity::IntakeShared,
                            crate::services::chat::queue_reactions::QUEUE_STANDALONE_PENDING_REACTION,
                            "start_failure_retained",
                        )
                        .await;
                }
            }
        }
        if decision.is_some()
            && let Some(shared) = shared
        {
            tokio::spawn(async move {
                if let Some(token) = token
                    && let Err(error) = token_released(&shared, channel, &mailbox, &token).await
                {
                    tracing::warn!(channel_id=channel.get(),%error,"failed episode remains closing");
                    return;
                }
                shared.wake_owner_drive(channel);
            });
        }
        Ok(decision)
    }
    pub(super) fn finish_attempt(
        self,
        turn: &StreamingTurn<'_>,
        result: Attempt,
        pending: Option<RetryObservation>,
    ) -> Attempt {
        let pre_key_hold =
            crate::services::claude_tui::owner_input::pre_key_hold_enabled(turn.channel_id);
        let Err(error) = result else { return Ok(()) };
        let bound = crate::services::claude::hosted_turn::take_owner_bound_failure();
        let cancelled = turn
            .cancel
            .cancelled
            .load(std::sync::atomic::Ordering::Acquire);
        let before_key = turn.cancel.native_stop.first_key().stopped_before_key();
        let stopped = cancelled || before_key;
        if stopped {
            crate::logging::intake_timing::note_cancelled();
        }
        let proof = error.proof();
        let unsent = !self.recovery.repaired() && !bound && proof.no_key();
        if self.hosted_seed_stopped(&turn.cancel) {
            return Err(error);
        }
        if pre_key_hold && unsent && !stopped && proof == Refusal::BeforeKey(Cause::InvalidPrompt) {
            let channel = crate::domain::ids::ChannelId::new(turn.channel_id);
            let result = tokio::runtime::Handle::current().block_on(self.fail(
                turn.shared.cloned(),
                channel,
                error.as_str().to_owned(),
            ));
            if let Err(cause) = result {
                tracing::warn!(channel_id = turn.channel_id, %cause, "invalid input settlement deferred");
            }
            return Err(error);
        }
        if unsent
            && !stopped
            && let Some((cause, read)) = pending
        {
            self.wait_for_retry(turn.channel_id, turn.provider, cause, read);
        }
        if stopped || unsent {
            let cleanup =
                turn.cancel.is_completion_cleanup() && turn.cancel.cancel_source_kind().is_none();
            if unsent && !before_key && (!cancelled || cleanup) {
                crate::services::provider::hosted_before_start::ended_untouched_without_stop(
                    &turn.cancel,
                );
            }
            return Err(error);
        }
        let kind = match turn.host {
            _ if self.recovery.repaired() => Kind::Opaque,
            TurnHost::Refused(refusal) => match confirmed(refusal) {
                Some(kind) => kind,
                None => return Err(error),
            },
            _ => Kind::Opaque,
        };
        let shared = turn.shared.cloned();
        match tokio::runtime::Handle::current().block_on(self.commit(
            kind,
            error.as_str().to_owned(),
            shared,
            crate::domain::ids::ChannelId::new(turn.channel_id),
            Some(turn.cancel.clone()),
        )) {
            Ok(None) => Err(error),
            Ok(Some(_)) | Err(_) => Err(EffectFailure::start_failed()),
        }
    }
}
impl Failure {
    fn hosted_seed_stopped(&self, cancel: &crate::services::provider::CancelToken) -> bool {
        let stop = cancel.hosted_interrupt_state();
        if !stop.is_some_and(|s| s.user_stop.load(std::sync::atomic::Ordering::Acquire)) {
            return false;
        }
        let (front, number) = (self.front.clone(), self.number);
        let authority =
            crate::services::turn_orchestrator::SeedStopAuthority::Claimed { front, number };
        let cancelled = self.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            owner.cancel_seed_not_sent(authority)
        });
        tokio::runtime::Handle::current()
            .block_on(cancelled)
            .is_ok()
    }

    pub fn wait_for_retry(
        &self,
        channel: u64,
        provider: &ProviderKind,
        cause: RetryWaitCause,
        mut read: CauseRead,
    ) {
        let (front, number) = (self.front.clone(), self.number);
        let now = crate::services::chat::queue::input_owner::drive::wall_ms(channel);
        use crate::services::session_host::hosted_run;
        let mut probe = move || {
            read(|record| {
                let run = hosted_run::of(record)?;
                if run.alive() {
                    run.asks_approval().ok()
                } else {
                    None
                }
            })
        };
        let first = probe();
        let blocked = first.screen() == Screen::Blocked;
        let claude = *provider == ProviderKind::Claude;
        let supervised =
            claude && crate::services::chat::watch::supervisor::observes(provider, channel);
        let project_start = match first {
            Probe::Unstarted(pool) if supervised => {
                use crate::services::chat::session_choice::active_project_thread;
                use crate::services::tui_prompt_dedupe::binding_context::execution_context;
                let active = tokio::runtime::Handle::current()
                    .block_on(active_project_thread(&pool, channel));
                cause
                    .nonce()
                    .filter(|_| matches!(active, Ok(true)))
                    .and_then(|nonce| execution_context("claude", nonce).ok())
                    .filter(|ctx| ctx.channel_id == Some(channel))
                    .map(|ctx| ctx.created_at.timestamp_millis().max(0) as u64)
            }
            _ => None,
        };
        let read: held_watch::ScreenProbe = Box::new(move || probe().screen());
        let mailbox = self.mailbox.clone();
        let entered = self.mailbox.v2_request(move |slot| {
            let owner = slot.as_mut().ok_or("V2 not adopted")?;
            if !owner.owns_claim(&front, number) {
                return Ok(());
            }
            if let Some(started) = project_start {
                owner.wait_for_project_start(&front, cause, now, started)?;
            } else if claude
                && let Some(nonce) = cause.nonce()
                && (supervised && blocked || owner.first_screen() == Some(nonce))
            {
                owner.observe_first_screen(nonce, Screen::Blocked)?;
                owner.hold_front(&front)?;
            } else if blocked {
                owner.end_episode_for_turn(&front)?;
                owner.hold_front(&front)?;
                held_watch::arm(channel, read);
            } else if let Some(seq) =
                owner.enter_retry_wait_claimed((&front, number), cause, now)?
            {
                held_watch::arm(channel, released(mailbox, front.1.message_id, seq, read));
            }
            Ok(())
        });
        if let Err(error) = tokio::runtime::Handle::current().block_on(entered) {
            tracing::warn!(channel_id = channel, %error, "retry wait not recorded");
        }
    }
}

fn released(
    mailbox: ChannelMailboxHandle,
    message: u64,
    wait_seq: u64,
    mut read: held_watch::ScreenProbe,
) -> held_watch::ScreenProbe {
    Box::new(move || match read() {
        Screen::Ready => {
            let release = mailbox.v2_request(move |slot| {
                let owner = slot.as_mut().ok_or("V2 not adopted")?;
                owner.release_retry_wait(message, wait_seq)
            });
            match tokio::runtime::Handle::current().block_on(release) {
                Ok(true) => Screen::Ready,
                Ok(false) => Screen::Gone,
                Err(_) => Screen::Unknown,
            }
        }
        other => other,
    })
}

#[cfg(all(test, unix))]
#[path = "start_failure_state_tests.rs"]
mod tests;

#[cfg(all(test, unix))]
#[path = "start_failure_seed_tests.rs"]
mod seed_tests;
