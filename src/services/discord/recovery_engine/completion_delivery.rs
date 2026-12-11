//! Recovery terminal delivery + visible completion cluster (#3834 decompose split).
//!
//! Behavior-preserving extraction from `recovery_engine.rs`: terminal recovery
//! relay helpers, visible completion/status-panel completion helpers, and their
//! unit tests. The root facade re-imports/re-exports the entry points so existing
//! call sites keep their `recovery_engine::...` paths. Moved verbatim except for
//! module-local visibility required by the new child-module boundary.

use super::unadopted_answer::UnadoptedAnswer;
use super::*;
use crate::services::discord::outbound::body_census::{BodyOffer, BodySource};
use crate::services::tui_o::cutover::{
    BodyClaim, BodySend, BodySite, IdentityError, claim_then_send_at,
};
use crate::services::turn_orchestrator::captured_ready_delivery::CapturedReadyDeliveryWrite;
use futures::future::BoxFuture;
use tokio::sync::oneshot;

pub const RECOVERY_NEUTRAL_NOTICE: &str = "ℹ️ 이전 실행은 종료됐거나 입력 가능한 상태지만, 이전 요청의 완료 여부는 확인하지 못했습니다. 요청을 자동으로 다시 실행하지는 않았습니다.";

// Only the exact registered notice masks a body; a saved partial before it still counts.
async fn registered_notice<T>(
    source: BodySource,
    site: BodySite,
    text: &str,
    next: impl std::future::Future<Output = T>,
) -> T {
    let next = Box::pin(next);
    if text == RECOVERY_NEUTRAL_NOTICE {
        source.observe(site, BodyOffer::NonBody, next).await
    } else {
        next.await
    }
}

pub(super) fn should_advance_recovery_dispatch_after_relay(relay_ok: bool) -> bool {
    relay_ok
}

pub struct CapturedRecoveryDelivery {
    pub(super) outcome: RecoveryRelayOutcome,
    pub(super) pending_anchor: Option<terminal_text_idempotency::PendingRecoveryAnchor>,
    /// Only the bodyless neutral notice was sent: the answer itself stays undelivered.
    pub(super) body_withheld: bool,
}

/// Only this captured recovery outcome can cross into the mailbox commit command.
pub struct CapturedReadyDeliveryCommit {
    pub(super) shared: Arc<SharedData>,
    pub(super) state: inflight::InflightTurnState,
    pub(super) actor: Option<Arc<CancelToken>>,
    pub(super) quiet_restart_generation: Option<u64>,
    pub(super) delivery: CapturedRecoveryDelivery,
}

impl CapturedReadyDeliveryCommit {
    /// Runs in the actor step that checked the token.
    fn commit(mut self, current: Option<&Arc<CancelToken>>) -> Option<Self> {
        if let Some(generation) = self.quiet_restart_generation {
            self.state = super::restore_inflight::adopt_quiet_drain_restart(
                &self.state,
                generation,
                current,
            )?;
            return Some(self);
        }
        if let Some(pending) = self.delivery.pending_anchor.take()
            && !matches!(
                pending.bind_after_actor_check(&self.shared, &mut self.state),
                inflight::GuardedSaveOutcome::Saved
            )
        {
            return None;
        }
        let delivered = matches!(self.delivery.outcome, RecoveryRelayOutcome::Delivered);
        let withheld = delivered && self.delivery.body_withheld;
        if withheld {
            // The notice ends the turn, not its answer: the row is marked for receipt settlement
            // and never claims the body or advances its cursor.
            let stamp = inflight::TerminalReceiptStamp {
                outcome: crate::db::turns::TerminalOutcome::Failed,
                confirmed_at: chrono::Utc::now(),
            };
            self.state.terminal_receipt.get_or_insert(stamp);
        } else if delivered {
            self.state.terminal_delivery_committed = true;
            self.state.response_sent_offset = self.state.full_response.len();
            // The scheduled outcome is stored with the commit it settles.
            let outcome = crate::services::discord::scheduled_turn::recovery_delivered_outcome(
                &self.state,
                &self.state.full_response,
            );
            self.state.scheduled.set_outcome(outcome);
        } else {
            self.state.recovery_relay_attempts =
                self.state.recovery_relay_attempts.saturating_add(1);
        }
        // Row writers still use the existing save-generation CAS. A failed or
        // uncertain transport persists its retry without releasing the obligation.
        (matches!(
            inflight::save_inflight_state_if_identity_unchanged(
                &mut self.state,
                "recovery_idle_captured_response",
            ),
            inflight::GuardedSaveOutcome::Saved
        ) && (withheld || self.state.terminal_delivery_completed()))
        .then_some(self)
    }
}

struct CapturedDeliveryWrite {
    payload: CapturedReadyDeliveryCommit,
    reply: oneshot::Sender<Box<CapturedReadyDeliveryCommit>>,
}

impl CapturedReadyDeliveryWrite for CapturedDeliveryWrite {
    fn expected_actor(&self) -> Option<&Arc<CancelToken>> {
        self.payload.actor.as_ref()
    }

    fn commit(self: Box<Self>, current: Option<&Arc<CancelToken>>) {
        let Self { payload, reply } = *self;
        if let Some(committed) = payload.commit(current) {
            let _ = reply.send(Box::new(committed));
        }
    }
}

pub(super) async fn commit_captured_ready_delivery(
    mailbox: &ChannelMailboxHandle,
    payload: CapturedReadyDeliveryCommit,
) -> Option<CapturedReadyDeliveryCommit> {
    let (reply, answer) = oneshot::channel();
    mailbox
        .enqueue_captured_ready_delivery(Box::new(CapturedDeliveryWrite { payload, reply }))
        .ok()?;
    answer.await.ok().map(|committed| *committed)
}

impl From<RecoveryRelayOutcome> for CapturedRecoveryDelivery {
    fn from(outcome: RecoveryRelayOutcome) -> Self {
        Self {
            outcome,
            pending_anchor: None,
            body_withheld: false,
        }
    }
}

pub(super) async fn relay_captured_recovery_terminal_notice(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &super::inflight::InflightTurnState,
    text: &str,
) -> CapturedRecoveryDelivery {
    let hold = UnadoptedAnswer::NeutralNotice;
    relay_captured_recovery_text(http, shared, provider, state, text, hold).await
}

pub(super) async fn relay_captured_recovery_text(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &super::inflight::InflightTurnState,
    text: &str,
    hold: UnadoptedAnswer,
) -> CapturedRecoveryDelivery {
    let gateway = DiscordGateway::new(http.clone(), shared.clone(), provider.clone(), None);
    relay_captured(http, shared, provider, state, text, &gateway, hold).await
}

pub async fn relay_captured_recovery_terminal_notice_with_gateway(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &super::inflight::InflightTurnState,
    text: &str,
    gateway: &dyn super::super::gateway::TurnGateway,
) -> CapturedRecoveryDelivery {
    let hold = UnadoptedAnswer::NeutralNotice;
    relay_captured(http, shared, provider, state, text, gateway, hold).await
}

async fn relay_captured(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &super::inflight::InflightTurnState,
    text: &str,
    gateway: &dyn super::super::gateway::TurnGateway,
    hold: UnadoptedAnswer,
) -> CapturedRecoveryDelivery {
    if let Some(outcome) = relay_process_thread_body(shared, state, state.channel_id, text).await {
        return outcome.into();
    }
    // O posts this channel's TUI body: consume the captured range without sending or recording it.
    match o_owns_recovery_body(state, state.channel_id) {
        Ok(false) => {}
        Ok(true) => {
            #[cfg(unix)]
            super::super::outbound::completed_turn_ledger::o_pending::capture(provider, state)
                .await;
            return RecoveryRelayOutcome::Delivered.into();
        }
        Err(_) => return RecoveryRelayOutcome::TransientFailure.into(),
    }
    if let Some(delivery) = hold.hold(http, shared, state, text).await {
        return delivery;
    }
    let pinned = state.requires_pinned_terminal_recovery();
    #[cfg(all(any(test, feature = "test-support"), unix))]
    before_claim();
    let claim = carries_body(state, text).then(|| recovery_body_claim(state, state.channel_id));
    if !pinned {
        let relay = relay_recovery_terminal_notice_with_capture(
            http, shared, provider, state, text, true, claim,
        );
        return match relay.await {
            Ok(BodySend::Sent(delivery)) => delivery,
            Ok(BodySend::OwnedByO) => {
                #[cfg(unix)]
                super::super::outbound::completed_turn_ledger::o_pending::capture(provider, state)
                    .await;
                RecoveryRelayOutcome::Delivered.into()
            }
            Err(_) => RecoveryRelayOutcome::TransientFailure.into(),
        };
    }
    #[cfg(unix)]
    let committed = super::super::turn_bridge::publish_retained_terminal_recovery(
        shared, gateway, state, text, claim,
    )
    .await;
    #[cfg(not(unix))]
    let committed = {
        let _ = (gateway, claim);
        false
    };
    if committed {
        RecoveryRelayOutcome::Delivered
    } else {
        RecoveryRelayOutcome::TransientFailure
    }
    .into()
}

pub(super) async fn relay_recovery_terminal_notice(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &super::inflight::InflightTurnState,
    text: &str,
) -> RecoveryRelayOutcome {
    let relay = relay_recovery_terminal_notice_with_capture(
        http, shared, provider, state, text, false, None,
    );
    match relay.await {
        Ok(BodySend::Sent(delivery)) => delivery.outcome,
        Ok(BodySend::OwnedByO) | Err(_) => RecoveryRelayOutcome::TransientFailure,
    }
}

async fn relay_recovery_terminal_notice_with_capture(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &super::inflight::InflightTurnState,
    text: &str,
    capture_anchor: bool,
    claim: Option<BodyClaim<'_>>,
) -> Result<BodySend<CapturedRecoveryDelivery>, IdentityError> {
    let Some(channel_id) = super::inflight::opt_channel_id(state.channel_id) else {
        tracing::warn!(
            provider = %provider.as_str(),
            "recovery terminal notice skipped because persisted channel id is zero"
        );
        return Ok(BodySend::Sent(
            RecoveryRelayOutcome::TransientFailure.into(),
        ));
    };
    let recovery_context = RecoveryDeliveryContext::from_state(
        shared,
        provider,
        state,
        None,
        shared.restart.current_generation,
    )
    .map(|context| {
        if capture_anchor {
            context.capture_anchor_updates(state)
        } else {
            context
        }
    });
    let relay = BodySource::from_state(state).observe(
        BodySite::RecoveryNotice,
        BodyOffer::recovered(carries_body(state, text)),
        relay_recovered_body_to_placeholder(
            http,
            shared,
            channel_id,
            super::inflight::opt_message_id(state.current_msg_id),
            text,
            recovery_context.as_ref(),
            claim,
        ),
    );
    let outcome = registered_notice(
        BodySource::from_state(state),
        BodySite::RecoveryNotice,
        text,
        relay,
    )
    .await?;
    let BodySend::Sent(outcome) = outcome else {
        return Ok(BodySend::OwnedByO);
    };
    Ok(BodySend::Sent(CapturedRecoveryDelivery {
        outcome,
        pending_anchor: recovery_context
            .as_ref()
            .and_then(RecoveryDeliveryContext::pending_anchor_after_delivery),
        body_withheld: false,
    }))
}

/// The recovery notice for a turn that left no answer text.
pub(super) const RECOVERED_WITHOUT_TEXT: &str = "(복구됨 — 응답 텍스트 없음)";

/// Recorded kind counts only for the row's own channel; any other destination is unknown.
/// Only a relay carrying the recovered answer claims the channel, as it is sent.
fn recovery_body_claim(
    state: &super::inflight::InflightTurnState,
    destination: u64,
) -> BodyClaim<'static> {
    state.tui_body_claim(destination)
}

fn o_owns_recovery_body(
    state: &super::inflight::InflightTurnState,
    destination: u64,
) -> Result<bool, IdentityError> {
    recovery_body_claim(state, destination).peek_o_owns_tui_output_for_channel()
}

/// Whether `text` carries the turn's answer: blank text and the empty-response notice (the O
/// marker) do not.
pub(in crate::services::discord) fn carries_body(
    state: &super::inflight::InflightTurnState,
    text: &str,
) -> bool {
    !text.trim().is_empty()
        && text != RECOVERED_WITHOUT_TEXT
        && text != interrupted_recovery_message(state, "")
}

/// The body-free marker Notice to show instead of a recovered body on an O-owned destination.
fn o_recovery_marker(
    state: &super::inflight::InflightTurnState,
    destination: ChannelId,
) -> Result<Option<String>, IdentityError> {
    Ok(o_owns_recovery_body(state, destination.get())?
        .then(|| interrupted_recovery_message(state, "")))
}

async fn relay_process_thread_body(
    shared: &Arc<SharedData>,
    state: &super::inflight::InflightTurnState,
    channel: u64,
    text: &str,
) -> Option<RecoveryRelayOutcome> {
    state.routine_presentation.process_thread.as_ref()?;
    relay_pinned_process_thread_body(shared, state, channel, text).await
}

#[inline(never)]
fn relay_pinned_process_thread_body<'a>(
    shared: &'a Arc<SharedData>,
    state: &'a super::inflight::InflightTurnState,
    channel: u64,
    text: &'a str,
) -> BoxFuture<'a, Option<RecoveryRelayOutcome>> {
    Box::pin(async move {
        if !carries_body(state, text) {
            return state
                .restore_process_thread_scope(channel)
                .await
                .err()
                .map(|_| RecoveryRelayOutcome::TransientFailure);
        }
        let delivered = match super::inflight::opt_channel_id(channel) {
            Some(channel) => {
                super::super::turn_bridge::recover_routine_process_body(
                    shared, state, channel, text,
                )
                .await
            }
            None => false,
        };
        Some(if delivered {
            RecoveryRelayOutcome::Delivered
        } else {
            RecoveryRelayOutcome::TransientFailure
        })
    })
}

/// Recovered-body relay: unchanged for Legacy; on an O-owned channel only the marker, and
/// without a recovery context so no delivery evidence is recorded for O's body.
pub(super) async fn relay_recovery_body_to_placeholder(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    state: &super::inflight::InflightTurnState,
    channel_id: ChannelId,
    placeholder: Option<MessageId>,
    text: &str,
    recovery_context: Option<&RecoveryDeliveryContext>,
) -> RecoveryRelayOutcome {
    if let Some(outcome) = relay_process_thread_body(shared, state, channel_id.get(), text).await {
        return outcome;
    }
    let Ok(marker) = o_recovery_marker(state, channel_id) else {
        return RecoveryRelayOutcome::TransientFailure;
    };
    #[cfg(unix)]
    if marker.is_some()
        && let Some(provider) = state.provider_kind()
    {
        #[cfg(unix)]
        super::super::outbound::completed_turn_ledger::o_pending::capture(&provider, state).await;
    }
    let claim = (marker.is_none() && carries_body(state, text))
        .then(|| recovery_body_claim(state, channel_id.get()));
    let (text, recovery_context) = match marker.as_deref() {
        Some(marker) => (marker, None),
        None => (text, recovery_context),
    };
    let relay = BodySource::from_state(state).observe(
        BodySite::RecoveryNotice,
        BodyOffer::recovered(marker.is_none() && carries_body(state, text)),
        relay_recovered_body_to_placeholder(
            http,
            shared,
            channel_id,
            placeholder,
            text,
            recovery_context,
            claim,
        ),
    );
    match registered_notice(
        BodySource::from_state(state),
        BodySite::RecoveryNotice,
        text,
        relay,
    )
    .await
    {
        Ok(BodySend::Sent(outcome)) => outcome,
        // O took the channel since the peek; the retry shows its marker instead.
        Ok(BodySend::OwnedByO) | Err(_) => RecoveryRelayOutcome::TransientFailure,
    }
}

/// Restart recovery notice. Only non-target runtimes can relay its recovered body.
pub(super) async fn relay_recovery_body_notice(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &super::inflight::InflightTurnState,
    text: &str,
) -> RecoveryRelayOutcome {
    if let Some(outcome) = relay_process_thread_body(shared, state, state.channel_id, text).await {
        return outcome;
    }
    let channel_id = super::inflight::opt_channel_id(state.channel_id);
    let owned = channel_id.map_or(Ok(false), |channel_id| {
        o_owns_recovery_body(state, channel_id.get())
    });
    if let Some(channel) = channel_id
        && owned.is_ok()
        && let Some(shadow) = restart_notice::confirmed_provider(provider, state)
    {
        #[cfg(unix)]
        if matches!(owned, Ok(true)) {
            super::super::outbound::completed_turn_ledger::o_pending::capture(provider, state)
                .await;
        }
        restart_notice::schedule(http, shared, state, channel, shadow, text).await;
        return RecoveryRelayOutcome::NoticeOnly;
    }
    let channel_id = match (owned, channel_id) {
        (Ok(true), Some(channel_id)) => channel_id,
        (Err(_), _) => return RecoveryRelayOutcome::TransientFailure,
        (_, channel) => {
            let claim = channel
                .filter(|_| carries_body(state, text))
                .map(|channel| recovery_body_claim(state, channel.get()));
            let notice = relay_recovery_terminal_notice_with_capture(
                http, shared, provider, state, text, false, claim,
            );
            return match notice.await {
                Ok(BodySend::Sent(delivery)) => delivery.outcome,
                Ok(BodySend::OwnedByO) | Err(_) => RecoveryRelayOutcome::TransientFailure,
            };
        }
    };
    let placeholder = super::inflight::opt_message_id(state.current_msg_id);
    relay_recovery_body_to_placeholder(http, shared, state, channel_id, placeholder, text, None)
        .await
}

/// Only the worktree-refusal producers use this nonbody envelope; delivery remains at the caller.
pub(super) async fn observe_worktree_recovery_refusal<T>(
    state: &super::inflight::InflightTurnState,
    notice: impl std::future::Future<Output = T>,
) -> T {
    BodySource::from_state(state)
        .observe(
            BodySite::RecoveredTerminal,
            BodyOffer::NonBody,
            Box::pin(notice),
        )
        .await
}

/// Deliver the recovered terminal text to Discord: edit the placeholder in
/// place when one was anchored, else (`placeholder == None`, e.g. TUI-direct —
/// `MessageId::new(0)` would panic) send a NEW message. Only `Delivered` lets
/// callers advance recovery (Codex P1); #3293 classifies failures so a
/// permanent Discord rejection (404/403/410) can end the retry loop. #3297
/// finding 2: the anchored path flattens errors into Strings, so a transient
/// classification gets a second opinion from an active channel probe.
// #3610 PR-2: surfaced to `recovery_paths::restart` so the anchor-repost fallback
// can drive the same delivery path (send-NEW via the `placeholder == None` arm).
pub(in crate::services::discord) async fn relay_recovered_terminal_text_to_placeholder(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    placeholder: Option<MessageId>,
    text: &str,
    recovery_context: Option<&RecoveryDeliveryContext>,
) -> RecoveryRelayOutcome {
    let source = recovery_context
        .map(|context| context.census.clone())
        .unwrap_or_else(BodySource::inherited);
    let relay = source.clone().observe(
        BodySite::RecoveredTerminal,
        BodyOffer::recovered(!text.trim().is_empty() && text != RECOVERED_WITHOUT_TEXT),
        relay_recovered_body_to_placeholder(
            http,
            shared,
            channel_id,
            placeholder,
            text,
            recovery_context,
            None,
        ),
    );
    match registered_notice(source, BodySite::RecoveredTerminal, text, relay).await {
        Ok(BodySend::Sent(outcome)) => outcome,
        Ok(BodySend::OwnedByO) | Err(_) => RecoveryRelayOutcome::TransientFailure,
    }
}

/// [`relay_recovered_terminal_text_to_placeholder`] for a body that ends a pending O adoption:
/// `claim` is taken only at the transport, after the durable-anchor and lease checks.
pub(in crate::services::discord) async fn relay_recovered_body_to_placeholder(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    channel_id: ChannelId,
    placeholder: Option<MessageId>,
    text: &str,
    recovery_context: Option<&RecoveryDeliveryContext>,
    claim: Option<BodyClaim<'_>>,
) -> Result<BodySend<RecoveryRelayOutcome>, IdentityError> {
    let mut reused_recorded_anchor = false;
    let placeholder = match placeholder {
        Some(placeholder) => Some(placeholder),
        None => match recovery_context.and_then(RecoveryDeliveryContext::anchor_reuse_decision) {
            Some(terminal_text_idempotency::RecoveryAnchorReuse::DurableAlreadyDelivered(
                anchor,
            )) => {
                tracing::info!(
                    channel_id = channel_id.get(),
                    anchor_msg_id = anchor.get(),
                    "recovery no-anchor delivery: durable range already delivered; skipping Discord POST"
                );
                return Ok(BodySend::Sent(RecoveryRelayOutcome::Delivered));
            }
            Some(terminal_text_idempotency::RecoveryAnchorReuse::InflightAnchor(anchor)) => {
                reused_recorded_anchor = true;
                Some(anchor)
            }
            None => None,
        },
    };
    if let Some(placeholder) = placeholder {
        footer_view_reconciler::note_footer_suppressed_for_message_takeover(
            channel_id,
            placeholder,
        );
        if reused_recorded_anchor {
            tracing::info!(
                channel_id = channel_id.get(),
                anchor_msg_id = placeholder.get(),
                "recovery no-anchor delivery: reusing recorded anchor"
            );
        }
    }
    let delivery = match placeholder {
        Some(placeholder) => {
            use super::recovery_paths::controller_cutover as cc;
            // #3089 A6a/#3998 S1-f2: anchored short-replace via the unified
            // controller; the adapter maps the verdict to `RecoveryRelayOutcome`
            // AND re-runs the #3297 probe. None / empty stay legacy.
            if cc::recovery_short_replace_should_cutover(true, text) {
                let gateway =
                    DiscordGateway::new(http.clone(), shared.clone(), ProviderKind::Claude, None);
                let outcome = cc::deliver_recovery_replace_via_controller(
                    &gateway,
                    shared,
                    &ProviderKind::Claude,
                    http,
                    channel_id,
                    placeholder,
                    text,
                    recovery_context,
                    claim,
                )
                .await;
                return Ok(BodySend::Sent(outcome));
            }
            let replace = || {
                terminal_text_idempotency::replace_anchored_terminal_text(
                    http,
                    channel_id,
                    placeholder,
                    text,
                    shared,
                    recovery_context,
                )
            };
            match recovery_context
                .map(|context| context.census.clone())
                .unwrap_or_else(BodySource::inherited)
                .scope(claim_then_send_at(
                    BodySite::RecoveredTerminal,
                    claim,
                    replace,
                ))
                .await?
            {
                BodySend::Sent(delivery) => delivery,
                BodySend::OwnedByO => return Ok(BodySend::OwnedByO),
            }
        }
        None => {
            return terminal_text_idempotency::relay_no_anchor_terminal_text(
                http,
                shared,
                channel_id,
                text,
                recovery_context,
                claim,
            )
            .await;
        }
    };
    let outcome = match delivery {
        Ok(()) => RecoveryRelayOutcome::Delivered,
        Err(error) => {
            let classified =
                super::recovery_paths::shared::classify_recovery_relay_error(error.as_ref());
            super::recovery_paths::shared::escalate_transient_relay_outcome_with_probe(
                classified,
                || super::recovery_paths::restart::probe_channel_liveness(http, channel_id),
            )
            .await
        }
    };
    Ok(BodySend::Sent(outcome))
}

/// Outcome of `complete_recovery_visible_turn` exposed to callers so they can
/// tell whether recovery emitted the visible completion UI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum RecoveryCompletionOutcome {
    /// Visible completion emitted (or status-panel-v2 was disabled / no
    /// status message id was wired). Callers may proceed with downstream
    /// dispatch / analytics / mailbox finalization as before.
    Emitted,
}

impl RecoveryCompletionOutcome {
    /// `true` when callers should proceed with downstream side effects.
    pub(super) fn should_proceed(self) -> bool {
        matches!(self, RecoveryCompletionOutcome::Emitted)
    }
}

/// #3099: a TUI-injected external-input (task-notification) turn can complete
/// via recovery with `user_msg_id == 0`. The `⏳ → ✅` reaction step is then
/// skipped (there is no anchored Discord user message), but the hourglass was
/// added to a real notify-bot message tracked by the prompt anchor. Such a turn
/// needs the anchor-lifecycle cleanup so the `⏳` is removed from the injected
/// message instead of going stale.
fn recovery_inflight_needs_anchor_lifecycle_cleanup(
    state: &super::inflight::InflightTurnState,
) -> bool {
    state.user_msg_id == 0
        && state.tmux_session_name.is_some()
        && matches!(
            state.turn_source,
            super::inflight::TurnSource::ExternalInput
                | super::inflight::TurnSource::ExternalAdopted
        )
}

pub(super) async fn complete_recovery_visible_turn(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &super::inflight::InflightTurnState,
    background: bool,
    source: &'static str,
) -> RecoveryCompletionOutcome {
    complete_recovery_visible_turn_with_sniffer(
        http,
        shared,
        provider,
        state,
        background,
        source,
        |tmux_session_name| async move {
            // #4353: `super::tmux` is cfg(unix). No tmux pane means nothing can be
            // pending in one.
            #[cfg(unix)]
            {
                super::tmux::sniff_background_agent_pending_for_completion(
                    tmux_session_name.as_deref(),
                    true,
                )
                .await
            }
            #[cfg(not(unix))]
            {
                let _ = tmux_session_name;
                false
            }
        },
    )
    .await
}

async fn complete_recovery_visible_turn_with_sniffer<S, SniffFuture>(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &super::inflight::InflightTurnState,
    background: bool,
    source: &'static str,
    sniff_background_agent_pending: S,
) -> RecoveryCompletionOutcome
where
    S: FnOnce(Option<String>) -> SniffFuture,
    SniffFuture: std::future::Future<Output = bool>,
{
    let Some(channel_id) = super::inflight::opt_channel_id(state.channel_id) else {
        tracing::warn!(
            provider = %provider.as_str(),
            "recovery visible completion skipped because persisted channel id is zero"
        );
        return RecoveryCompletionOutcome::Emitted;
    };
    // A recovery/orphan turn may carry no user message (user_msg_id == 0,
    // e.g. a TUI-direct turn). There is then no user message to react against,
    // so the ⏳→✅ reaction step is skipped while the quiescence gate and
    // status-panel completion still run. `MessageId::new(0)` would panic.
    let user_msg_id = super::inflight::optional_message_id(state.user_msg_id);

    // #4047: recovery completes from terminal evidence, not pane quiescence.
    // The TUI gate is retained as observation-only liveness/strict-signal
    // telemetry; it must not suppress the visible completion event or reaction.
    #[cfg(unix)]
    if let Some(tmux_session_name) = state.tmux_session_name.as_deref() {
        let outcome = super::tmux::run_tui_completion_gate(
            provider,
            channel_id,
            tmux_session_name,
            state.task_notification_kind,
        )
        .await;
        let _ = outcome;
    }

    let generation = state.born_generation;
    if let Some(user_msg_id) = user_msg_id {
        tv_done(
            shared,
            http,
            channel_id,
            user_msg_id,
            generation,
            "recovery_terminal_delivery",
        )
        .await;
    } else if recovery_inflight_needs_anchor_lifecycle_cleanup(state) {
        // #3099: user_msg_id==0 recovery completes this turn's own injected
        // prompt anchor, not the shared slot a later turn may own.
        if let Some(tmux_session_name) = state.tmux_session_name.as_deref() {
            let _ = super::turn_view_reconciler::anchor_completion::complete_tui_direct_anchor_lifecycle_for_inflight(
                shared,
                provider.as_str(),
                tmux_session_name,
                channel_id,
                state.injected_prompt_message_id,
                generation,
                "recovery_task_notification_anchor_cleanup_user_msg_zero",
            )
            .await;
        }
    }

    // #2427 D wire: explicit completion signal — most recovery paths
    // already call `clear_inflight_state` unconditionally; this is a
    // safety net for any branch that emits TurnCompleted without doing
    // so. user_msg_id guard defeats Pitfall #1 (next turn race).
    #[cfg(unix)]
    super::tmux::emit_explicit_inflight_cleanup_signal(
        provider,
        channel_id,
        state.user_msg_id,
        "turn_completed_recovery",
    );
    let started_at_unix = super::inflight::parse_started_at_unix(&state.started_at)
        .unwrap_or_else(|| chrono::Utc::now().timestamp());
    let Some(status_msg_id) = recovery_status_panel::completion_target(state, provider, channel_id)
    else {
        return RecoveryCompletionOutcome::Emitted;
    };

    complete_recovery_status_panel_with_sniffer(
        http,
        shared,
        provider,
        state,
        channel_id,
        status_msg_id,
        started_at_unix,
        background,
        source,
        sniff_background_agent_pending,
    )
    .await
}

#[cfg(all(any(test, feature = "test-support"), unix))]
thread_local! {
    /// Runs once, right before a recovery or bridge handoff claims its body.
    pub(super) static BEFORE_CLAIM: std::cell::RefCell<Option<Box<dyn FnOnce()>>> = const { std::cell::RefCell::new(None) };
}
#[cfg(all(any(test, feature = "test-support"), unix))]
pub(in crate::services::discord) fn before_claim() {
    BEFORE_CLAIM.with(|slot| {
        if let Some(run) = slot.borrow_mut().take() {
            run();
        }
    });
}

#[cfg(test)]
mod recovery_dispatch_gate_tests {
    #[test]
    fn recovery_dispatch_advance_requires_successful_relay() {
        assert!(super::should_advance_recovery_dispatch_after_relay(true));
        assert!(!super::should_advance_recovery_dispatch_after_relay(false));
    }
}

#[cfg(test)]
#[path = "recovery_completion_outcome_tests.rs"]
mod recovery_completion_outcome_tests;

#[cfg(test)]
mod no_anchored_placeholder_recovery_tests {
    //! Regression coverage for the msgid-0 panic class: a TUI-direct / recovery
    //! inflight legitimately carries `current_msg_id == 0` (never anchored a
    //! Discord placeholder, `status_message_id = None`) and may carry
    //! `user_msg_id == 0` (no Discord user message). The startup recovery /
    //! reattach loop derives placeholder / user message ids from these fields;
    //! before the fix it called `serenity::MessageId::new(0)`, which panics
    //! ("Attempted to call MessageId::new with invalid (0) value"). Because that
    //! loop awaits inline, one such inflight aborted recovery before
    //! `reconcile_done`, leaving the provider permanently degraded. These tests
    //! assert the conversion helpers and the watcher-restore seed never panic
    //! and yield a sane "no placeholder, recover watcher/session" result.
    use super::inflight::{InflightTurnState, optional_message_id};
    use crate::services::provider::ProviderKind;

    fn tui_direct_no_anchor_state() -> InflightTurnState {
        // TUI-direct turn: never anchored a Discord placeholder
        // (current_msg_id == 0, status_message_id == None) and has no Discord
        // user message (user_msg_id == 0), but DOES own a live tmux session.
        InflightTurnState::new(
            ProviderKind::Claude,
            4243,
            Some("adk-cc".to_string()),
            7,
            0, // user_msg_id == 0
            0, // current_msg_id == 0
            "tui direct prompt".to_string(),
            Some("session".to_string()),
            Some("AgentDesk-claude-adk-cc".to_string()),
            Some("/tmp/claude-transcript.jsonl".to_string()),
            None,
            0,
        )
    }

    // #3099: a TUI-injected task-notification turn recovered with
    // `user_msg_id == 0` skips the `⏳ → ✅` reaction step, so it must route to
    // the anchor-lifecycle cleanup that removes the hourglass from the injected
    // notify-bot message.
    #[test]
    fn recovery_external_input_zero_user_msg_needs_anchor_cleanup() {
        let mut state = tui_direct_no_anchor_state();
        state.turn_source = super::inflight::TurnSource::ExternalInput;
        assert!(super::recovery_inflight_needs_anchor_lifecycle_cleanup(
            &state
        ));

        let mut adopted = tui_direct_no_anchor_state();
        adopted.turn_source = super::inflight::TurnSource::ExternalAdopted;
        assert!(super::recovery_inflight_needs_anchor_lifecycle_cleanup(
            &adopted
        ));
    }

    #[test]
    fn recovery_loop_bindings_from_zero_state_are_none_not_panic() {
        // This mirrors the eager bindings at the top of the recovery loop body
        // (`restore_inflight_turns`) that previously panicked on a 0-valued
        // inflight before `reconcile_done` could be reached.
        let state = tui_direct_no_anchor_state();
        assert_eq!(state.current_msg_id, 0);
        assert_eq!(state.user_msg_id, 0);
        assert_eq!(state.status_message_id, None);

        let current_msg_id = optional_message_id(state.current_msg_id);
        let user_msg_id = optional_message_id(state.user_msg_id);
        assert_eq!(
            current_msg_id, None,
            "no anchored placeholder → relay step is skipped, not panicked"
        );
        assert_eq!(
            user_msg_id, None,
            "no Discord user message → reaction/analytics steps are skipped"
        );
    }

    // `super::super::tmux` is `#[cfg(unix)]`-only (the tmux relay is Unix-only),
    // so gate this test to Unix to keep the Windows cross-OS build green.
    #[cfg(unix)]
    #[test]
    fn watcher_restore_seed_skips_placeholder_but_preserves_session() {
        // The pane-alive reattach branch seeds the watcher from the inflight.
        // For a no-anchor turn there is no placeholder to restore, but the tmux
        // session/watcher must still be recovered — `restored_watcher_turn_from_inflight`
        // returns None (no placeholder) WITHOUT panicking, and the watcher is
        // spawned regardless by the caller.
        let state = tui_direct_no_anchor_state();
        let restored = super::super::tmux::restored_watcher_turn_from_inflight(
            &state,
            "AgentDesk-claude-adk-cc",
            true,
        );
        assert!(
            restored.is_none(),
            "current_msg_id == 0 yields no restored placeholder (no MessageId::new(0) panic)"
        );
    }

    #[test]
    fn recovered_transcript_turn_id_avoids_bogus_zero_key() {
        // user_msg_id == 0 must NOT key on discord:<channel>:0 (would collide /
        // overwrite across every no-user-message turn in the channel), and must
        // include a per-turn discriminator so repeated message-less turns in the
        // same session do not upsert-overwrite each other (Codex P2 r3).
        assert_eq!(
            super::recovered_transcript_turn_id(4243, 0, Some("session-abc"), Some(4096), "x"),
            "discord:4243:session:session-abc:off4096"
        );
        // No offset → fall back to the started_at timestamp discriminator.
        assert_eq!(
            super::recovered_transcript_turn_id(4243, 0, None, None, "2026-06-01 12:00:00"),
            "discord:4243:recovery:at2026-06-01-12-00-00"
        );
        // Two message-less turns in the same session must NOT collide.
        let a = super::recovered_transcript_turn_id(4243, 0, Some("s"), Some(100), "t");
        let b = super::recovered_transcript_turn_id(4243, 0, Some("s"), Some(200), "t");
        assert_ne!(a, b);
        // A real user message keeps the legacy message-keyed transcript id.
        assert_eq!(
            super::recovered_transcript_turn_id(4243, 99, Some("session-abc"), Some(4096), "x"),
            "discord:4243:99"
        );
    }
}
