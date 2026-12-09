//! Durable custody and settlement for a detached episode.

use super::*;
use crate::services::agent_protocol::RuntimeHandoffKind::{ClaudeTui, CodexTui};
use crate::services::discord::gateway::ClassifiedOutboundPostError;
use crate::services::discord::outbound::body_census::{BodyOffer, BodySource};
use crate::services::discord::shared_state::health_ports::ChannelRuntimeLookup;
use crate::services::discord::{
    inflight::{CodexRange, InflightTurnIdentity, RelayOwnerKind, load_inflight_state_read_only},
    outbound::{self, delivery_record as dr},
};
use crate::services::tui_o::cutover::{BodySend, BodySite, IdentityError, claim_then_send_at};

/// Settle a receipt or preserve detached output before any publish-only phase.
pub(super) async fn prepare_receipt_disposition(
    ctx: &TerminalOutcomeDeliveryContext,
    state: &mut TerminalOutcomeDeliveryState,
    busy_readiness_timeout: bool,
) -> (
    rowless_receipt::TerminalReceiptDisposition,
    bool,
    TerminalOutcomeDeliveryOutcome,
) {
    // The pre-loop gate proved the raw capture before display normalization.
    // A later source generation cannot undo a confirmed transport receipt.
    let receipt_disposition = if ctx.preloop_receipt_confirmed {
        rowless_receipt::TerminalReceiptDisposition::AlreadyDelivered
    } else {
        rowless_receipt::decision(rowless_receipt::ReceiptDecisionInput::from_terminal(
            ctx, state,
        ))
    };
    let mut preserve = false;
    let mut outcome = TerminalOutcomeDeliveryOutcome::Completed;
    if receipt_disposition != rowless_receipt::TerminalReceiptDisposition::Continue
        && (receipt_disposition != rowless_receipt::TerminalReceiptDisposition::AlreadyDelivered
            || ctx.cancelled)
    {
        let cancel_source = state
            .cancel_token
            .cancel_source()
            .unwrap_or_else(|| tmux_runtime::ANONYMOUS_TURN_BRIDGE_TEARDOWN_REASON.to_string());
        if ctx.cancelled
            && (ctx.bridge_output_owner.is_some()
                || receipt_disposition
                    == rowless_receipt::TerminalReceiptDisposition::AlreadyDelivered)
        {
            preserve |= cancel_prompt_replace::settle_cancelled_episode_work(
                &state.shared_owned,
                state.dispatch_id.as_deref(),
                &cancel_source,
                &mut state.active_background_child_session_ids,
            )
            .await;
        }
        if receipt_disposition == rowless_receipt::TerminalReceiptDisposition::AlreadyDelivered {
            return (receipt_disposition, preserve, outcome);
        }
        preserve = true;
        if ctx.bridge_output_owner.is_some() {
            outcome = TerminalOutcomeDeliveryOutcome::DeferredToOwner;
        } else {
            let delivery_body = detached_delivery_body(
                &state.shared_owned,
                ctx.channel_id,
                &state.provider,
                &state.inflight_state,
                &state.full_response,
                state.response_sent_offset,
                &state.cancel_token,
                ctx.cancelled,
                ctx.is_prompt_too_long,
                state.gateway.as_ref(),
                state.terminal_empty_response_notice.as_deref(),
            );
            // A protected request's custody settles its dispatch only after an ordinary classification.
            let replay_ordinary = crate::services::discord::replay_policy::ordinary_outcome(
                state.shared_owned.pg_pool.as_ref(),
                &state.cancel_token,
                &state.inflight_state,
            )
            .await;
            outcome = match preserve_or_publish(Handoff {
                provider: &state.provider,
                local: &state.inflight_state,
                admitted: ctx.codex_tui_terminal_range.as_ref(),
                content: &state.full_response,
                // Cancelled bodies may carry answer text; the other rendered bodies are guidance.
                notice: !ctx.cancelled && delivery_body.is_some(),
                delivery_body: delivery_body.as_deref(),
                empty_recovery_notice: (!state.resume_failure_detected
                    && !ctx.recovery_retry
                    && !busy_readiness_timeout
                    && state.full_response.trim().is_empty())
                .then(|| empty_response_recovery::empty_response_guidance(ctx.rx_disconnected)),
                response_sent_offset: state.response_sent_offset,
                channel_id: ctx.channel_id,
                old_anchor: ctx.current_msg_id,
                watcher_owner_channel_id: ctx.watcher_owner_channel_id,
                tmux_last_offset: ctx.tmux_last_offset,
                cancelled: ctx.cancelled,
                cancel_source,
                children: &state.active_background_child_session_ids,
                dispatch_id: state.dispatch_id.as_deref(),
                adk_cwd: state.adk_cwd.as_deref(),
                should_complete: ctx.should_complete_work_dispatch_after_delivery
                    && replay_ordinary,
                should_fail: ctx.should_fail_dispatch_after_delivery && replay_ordinary,
                resume_failure: state.resume_failure_detected,
                recovery_retry: ctx.recovery_retry,
            })
            .await
            {
                Outcome::Deferred { key } => {
                    TerminalOutcomeDeliveryOutcome::DeferredToCustody { key }
                }
                Outcome::Unresolved { error } => {
                    TerminalOutcomeDeliveryOutcome::Unresolved { error }
                }
            };
        }
    }
    (receipt_disposition, preserve, outcome)
}

pub(super) async fn handle_known_owner(
    owner: BridgeOutputOwner,
    ctx: &TerminalOutcomeDeliveryContext,
    shared_owned: &Arc<SharedData>,
    gateway: &Arc<dyn TurnGateway>,
    provider: &ProviderKind,
    inflight_state: &InflightTurnState,
) {
    let ts = chrono::Local::now().format("%H:%M:%S");
    match owner {
        BridgeOutputOwner::WatcherRelay => {
            tracing::info!(target: TERMINAL_DELIVERY_LOG_TARGET,
                "  [{ts}] 👁 tmux watcher owns assistant relay; bridge skipped direct response delivery (channel {})",
                ctx.channel_id
            );
            // On O's channel the placeholder never carries a body, so the turn's end retires it.
            let o_panel = super::super::terminal_controller_cutover::bridge_o_body_peek_decision(
                ctx.channel_id,
                inflight_state,
                gateway.can_deliver_directly(),
            ) == Ok(true)
                && optional_durable_current_msg_id_from_detached(ctx.current_msg_id).is_some();
            if o_panel
                || should_delete_bridge_created_watcher_orphan_response(
                    ctx.watcher_handoff_claim_outcome,
                    ctx.bridge_created_response_placeholder_msg_id,
                    ctx.current_msg_id,
                )
            {
                // #3607: preserve committed terminal anchors; delete, record,
                // and retry only genuine non-terminal orphan spinners.
                cleanup_or_preserve_watcher_orphan_spinner(
                    shared_owned.clone(),
                    provider,
                    gateway.clone(),
                    ctx.channel_id,
                    ctx.current_msg_id,
                    inflight_state,
                )
                .await;
            }
        }
        BridgeOutputOwner::StandbyRelay => tracing::info!(target: TERMINAL_DELIVERY_LOG_TARGET,
            "  [{ts}] 👁 standby relay owns assistant relay; bridge skipped direct response delivery (channel {})",
            ctx.channel_id
        ),
    }
}

#[derive(serde::Serialize, serde::Deserialize)]
pub(super) struct RetrySnapshot {
    version: u8,
    provider: String,
    local: InflightTurnState,
    admitted: Option<CodexRange>,
    full_response: String,
    #[serde(default)]
    delivery_body: Option<String>,
    #[serde(default)]
    empty_recovery_notice: Option<String>,
    response_sent_offset: usize,
    channel_id: u64,
    old_anchor: u64,
    watcher_owner_channel_id: u64,
    tmux_last_offset: Option<u64>,
    cancelled: bool,
    cancel_source: String,
    children: Vec<i64>,
    dispatch_id: Option<String>,
    adk_cwd: Option<String>,
    should_complete: bool,
    should_fail: bool,
    resume_failure: bool,
    recovery_retry: bool,
    delivery_receipts: Vec<u64>,
    /// The stored body is a guidance notice, not the turn's answer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    notice: Option<bool>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    notice_post_attempted: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    archive_on_settle: bool,
}

impl RetrySnapshot {
    fn stored_guidance(&self) -> bool {
        if let Some(notice) = self.notice {
            return notice;
        }
        let Some(body) = self.delivery_body.as_deref().filter(|_| !self.cancelled) else {
            return false;
        };
        if [
            empty_response_recovery::empty_response_guidance(true),
            empty_response_recovery::empty_response_guidance(false),
            ANCHORLESS_RECOVERY_NOTICE,
        ]
        .contains(&body)
        {
            return terminal_delivery_response_after_offset(
                &self.full_response,
                self.response_sent_offset,
                None,
            )
            .trim()
            .is_empty();
        }
        // Older snapshots rendered context errors with an optional banner and requester mention.
        let body = body
            .split_once("\n\n")
            .filter(|(banner, _)| {
                crate::services::discord::placeholder_live_events::is_session_panel_banner(banner)
            })
            .map_or(body, |(_, rest)| rest);
        let body = body
            .strip_prefix("<@")
            .and_then(|rest| rest.split_once("> "))
            .filter(|(id, _)| id.parse::<u64>().is_ok())
            .map_or(body, |(_, rest)| rest);
        body == prompt_too_long_guidance::render_terminal_guidance(&self.full_response)
    }
}

pub(super) struct Handoff<'a> {
    pub provider: &'a ProviderKind,
    pub local: &'a InflightTurnState,
    pub admitted: Option<&'a CodexRange>,
    pub content: &'a str,
    pub delivery_body: Option<&'a str>,
    pub notice: bool,
    pub empty_recovery_notice: Option<&'a str>,
    pub response_sent_offset: usize,
    pub channel_id: ChannelId,
    pub old_anchor: MessageId,
    pub watcher_owner_channel_id: ChannelId,
    pub tmux_last_offset: Option<u64>,
    pub cancelled: bool,
    pub cancel_source: String,
    pub children: &'a [i64],
    pub dispatch_id: Option<&'a str>,
    pub adk_cwd: Option<&'a str>,
    pub should_complete: bool,
    pub should_fail: bool,
    pub resume_failure: bool,
    pub recovery_retry: bool,
}

pub(super) enum Outcome {
    Deferred { key: String },
    Unresolved { error: String },
}

pub(super) fn detached_delivery_body(
    shared_owned: &SharedData,
    channel_id: ChannelId,
    provider: &ProviderKind,
    inflight_state: &InflightTurnState,
    full_response: &str,
    response_sent_offset: usize,
    cancel_token: &CancelToken,
    cancelled: bool,
    is_prompt_too_long: bool,
    gateway: &dyn TurnGateway,
    terminal_empty_response_notice: Option<&str>,
) -> Option<String> {
    let banner = DiscordTurnSessionBanner::new_with_turn_key(
        shared_owned,
        channel_id,
        provider,
        inflight_state.user_msg_id,
        Some(&inflight_state.started_at),
        inflight_state.turn_start_offset,
    );
    if cancelled {
        Some(cancelled_terminal_response(
            full_response,
            response_sent_offset,
            cancel_token.restart_mode(),
            &banner,
        ))
    } else if is_prompt_too_long {
        Some(banner.prefix(
            response_sent_offset == 0,
            prompt_too_long_guidance::render_for_requester(
                full_response,
                gateway.requester_mention().as_deref(),
            ),
        ))
    } else {
        terminal_empty_response_notice.map(|notice| {
            terminal_delivery_response_after_offset(
                full_response,
                response_sent_offset,
                Some(notice),
            )
        })
    }
}

pub(super) async fn preserve_or_publish(ctx: Handoff<'_>) -> Outcome {
    let snapshot = RetrySnapshot {
        version: 1,
        provider: ctx.provider.as_str().into(),
        local: ctx.local.clone(),
        admitted: ctx.admitted.cloned(),
        full_response: ctx.content.into(),
        delivery_body: ctx.delivery_body.map(str::to_owned),
        empty_recovery_notice: ctx.empty_recovery_notice.map(str::to_owned),
        response_sent_offset: ctx.response_sent_offset,
        channel_id: ctx.channel_id.get(),
        old_anchor: ctx.old_anchor.get(),
        watcher_owner_channel_id: ctx.watcher_owner_channel_id.get(),
        tmux_last_offset: ctx.tmux_last_offset,
        cancelled: ctx.cancelled,
        cancel_source: ctx.cancel_source,
        children: ctx.children.to_vec(),
        dispatch_id: ctx.dispatch_id.map(str::to_owned),
        adk_cwd: ctx.adk_cwd.map(str::to_owned),
        should_complete: ctx.should_complete,
        should_fail: ctx.should_fail,
        resume_failure: ctx.resume_failure,
        recovery_retry: ctx.recovery_retry,
        delivery_receipts: Vec::new(),
        notice: Some(ctx.notice),
        notice_post_attempted: false,
        archive_on_settle: false,
    };
    // Full captured source/episode/body survive a process restart. Do not replace
    // A's identity with the current row or today's source generation.
    let payload = serde_json::to_value(&snapshot).expect("retry snapshot serializes");
    let identity = serde_json::json!({
        "provider": snapshot.provider, "owner": snapshot.local.channel_id, "delivery": snapshot.channel_id,
        "user": snapshot.local.user_msg_id, "nonce": snapshot.local.turn_nonce, "started_at": snapshot.local.started_at,
        "tmux": snapshot.local.tmux_session_name, "source": snapshot.admitted.as_ref().map(|range| &range.source),
        "start": snapshot.local.turn_start_offset, "end": snapshot.tmux_last_offset,
        "path": snapshot.local.output_path, "born_generation": snapshot.local.born_generation,
        "sent_offset": snapshot.response_sent_offset, "body": outbound::outbound_fingerprint(&[&snapshot.full_response]),
    });
    let key = format!(
        "rowless-terminal:{}",
        outbound::outbound_fingerprint(&[&identity.to_string()])
    );
    match crate::services::discord::terminal_delivery_custody::persist(&key, &payload).await {
        Ok(()) => Outcome::Deferred { key },
        // A read/CAS error may mean another retained record exists. A blind
        // fallback POST here would race that record's publisher after restart.
        Err(error) => Outcome::Unresolved {
            error: format!("terminal custody did not acknowledge retention: {error}"),
        },
    }
}

#[cfg(any(test, feature = "test-support"))]
pub mod custody_test_adapter {
    use super::*;

    pub async fn retain(
        local: &InflightTurnState,
        admitted: &CodexRange,
    ) -> Result<String, String> {
        let provider = local.provider_kind().ok_or("custody provider")?;
        let notice = admitted
            .result
            .trim()
            .is_empty()
            .then(|| empty_response_recovery::empty_response_guidance(false));
        match preserve_or_publish(Handoff {
            provider: &provider,
            local,
            admitted: Some(admitted),
            content: &admitted.result,
            delivery_body: None,
            notice: false,
            empty_recovery_notice: notice,
            response_sent_offset: 0,
            channel_id: ChannelId::new(local.channel_id),
            old_anchor: MessageId::new(local.current_msg_id),
            watcher_owner_channel_id: ChannelId::new(local.delivery_record_owner_channel_id()),
            tmux_last_offset: Some(admitted.complete_record_end()),
            cancelled: false,
            cancel_source: String::new(),
            children: &[],
            dispatch_id: None,
            adk_cwd: None,
            should_complete: false,
            should_fail: false,
            resume_failure: false,
            recovery_retry: false,
        })
        .await
        {
            Outcome::Deferred { key } => Ok(key),
            Outcome::Unresolved { error } => Err(error),
        }
    }

    pub async fn resume(
        shared: &Arc<SharedData>,
        http: &Arc<serenity::Http>,
    ) -> Result<usize, String> {
        crate::services::discord::terminal_delivery_custody::drain_for_test(
            |mut payload, checkpoint| {
                let gateway = crate::services::discord::gateway::DiscordGateway::new(
                    http.clone(),
                    shared.clone(),
                    ProviderKind::Codex,
                    None,
                );
                async move {
                    let result =
                        resume_payload_with_gateway(shared, &gateway, &mut payload, &checkpoint)
                            .await;
                    (payload, result)
                }
            },
        )
        .await
    }
}

pub(in crate::services::discord) async fn resume(
    registry: &impl ChannelRuntimeLookup,
    payload: &mut serde_json::Value,
    checkpoint: &crate::services::discord::terminal_delivery_custody::CustodyCheckpoint,
) -> Result<bool, String> {
    let provider = payload
        .get("provider")
        .and_then(serde_json::Value::as_str)
        .and_then(ProviderKind::from_str)
        .ok_or("unknown custody provider")?;
    let channel_id = payload
        .get("channel_id")
        .and_then(serde_json::Value::as_u64)
        .filter(|id| *id != 0)
        .ok_or("invalid custody channel")?;
    let Some(shared) = registry
        .shared_for_provider_on_channel(&provider, ChannelId::new(channel_id))
        .await
    else {
        return Ok(false);
    };
    let Some(http) = shared.serenity_http_or_token_fallback() else {
        return Ok(false);
    };
    let gateway = crate::services::discord::gateway::DiscordGateway::new(
        http,
        shared.clone(),
        provider,
        None,
    );
    resume_payload_with_gateway(&shared, &gateway, payload, checkpoint).await
}

pub(super) async fn resume_payload_with_gateway(
    shared: &Arc<SharedData>,
    gateway: &dyn TurnGateway,
    payload: &mut serde_json::Value,
    checkpoint: &crate::services::discord::terminal_delivery_custody::CustodyCheckpoint,
) -> Result<bool, String> {
    let mut snapshot: RetrySnapshot =
        serde_json::from_value(payload.clone()).map_err(|e| e.to_string())?;
    let result = resume_with_gateway(shared, gateway, &mut snapshot, checkpoint).await;
    // The store persists progress even on false/Err before its next retry. A
    // successful POST followed by a failed dispatch must never be POSTed again.
    *payload = serde_json::to_value(snapshot).map_err(|e| e.to_string())?;
    result
}

pub(super) async fn resume_with_gateway(
    shared: &Arc<SharedData>,
    gateway: &dyn TurnGateway,
    snapshot: &mut RetrySnapshot,
    checkpoint: &crate::services::discord::terminal_delivery_custody::CustodyCheckpoint,
) -> Result<bool, String> {
    if snapshot.version != 1
        || snapshot.channel_id == 0
        || snapshot.old_anchor == 0
        || snapshot.watcher_owner_channel_id == 0
    {
        return Err("unsupported or invalid terminal custody snapshot".into());
    }
    let provider = ProviderKind::from_str(&snapshot.provider).ok_or("unknown custody provider")?;
    let channel = ChannelId::new(snapshot.channel_id);
    let owner_channel = ChannelId::new(snapshot.watcher_owner_channel_id);
    let tui = matches!(
        snapshot.local.body_runtime_kind(snapshot.local.channel_id),
        Some(ClaudeTui | CodexTui)
    );
    let claim = snapshot.local.tui_body_claim(snapshot.channel_id);
    let mut o_owns_body = match claim.peek_o_owns_tui_output_for_channel() {
        Ok(owned) => owned,
        Err(IdentityError::UnselectedTui) if tui => false,
        _ => return Ok(false),
    };
    // An empty TUI snapshot gets guidance only when its captured source has no answer either.
    if tui
        && snapshot.delivery_body.is_none()
        && snapshot.full_response.trim().is_empty()
        && let Some(notice) = snapshot.empty_recovery_notice.clone()
        && rowless_receipt::recover_empty_body(rowless_receipt::ReceiptDecisionInput {
            provider: &provider,
            channel_id: channel,
            current_msg_id: MessageId::new(snapshot.old_anchor),
            watcher_owner_channel_id: owner_channel,
            entry_was_rowless: true,
            codex_tui_terminal_range: snapshot.admitted.as_ref(),
            tmux_last_offset: snapshot.tmux_last_offset,
            inflight_state: &snapshot.local,
            full_response: &snapshot.full_response,
        })
        .is_ok_and(|answer| answer.trim().is_empty())
    {
        (snapshot.delivery_body, snapshot.notice) = (Some(notice), Some(true));
    }
    let tui_notice = tui && snapshot.stored_guidance();
    let retire_tui_body = tui && !tui_notice;
    // Older snapshots store rendered notices and answers in the same field.
    let mut offer = if tui_notice {
        BodyOffer::NonBody
    } else if snapshot.full_response.trim().is_empty() && snapshot.delivery_body.is_some() {
        BodyOffer::Unknown
    } else {
        BodyOffer::recovered(
            !response_portion_after_offset(&snapshot.full_response, snapshot.response_sent_offset)
                .trim()
                .is_empty(),
        )
    };
    if !retire_tui_body
        && snapshot.delivery_body.is_none()
        && snapshot.full_response.trim().is_empty()
        && let Some(notice) = snapshot.empty_recovery_notice.as_deref()
    {
        let recovered =
            rowless_receipt::recover_empty_body(rowless_receipt::ReceiptDecisionInput {
                provider: &provider,
                channel_id: channel,
                current_msg_id: MessageId::new(snapshot.old_anchor),
                watcher_owner_channel_id: owner_channel,
                entry_was_rowless: true,
                codex_tui_terminal_range: snapshot.admitted.as_ref(),
                tmux_last_offset: snapshot.tmux_last_offset,
                inflight_state: &snapshot.local,
                full_response: &snapshot.full_response,
            })?;
        offer = BodyOffer::recovered(!recovered.trim().is_empty());
        snapshot.delivery_body = Some(terminal_delivery_response_after_offset(
            &recovered,
            0,
            Some(notice),
        ));
    }
    let content = snapshot.delivery_body.clone().unwrap_or_else(|| {
        terminal_delivery_response_after_offset(
            &snapshot.full_response,
            snapshot.response_sent_offset,
            None,
        )
    });
    let chunks = crate::services::discord::formatting::split_message(&content);
    if !retire_tui_body && (chunks.is_empty() || content.trim().is_empty()) {
        return Err("custody has no independently publishable terminal body".into());
    }
    if snapshot.delivery_receipts.len() > chunks.len()
        || snapshot.delivery_receipts.iter().any(|id| {
            *id == 0
                || super::super::headless_delivery::is_synthetic_headless_message_id(
                    MessageId::new(*id),
                )
        })
    {
        return Err("invalid terminal custody transport receipts".into());
    }
    let decision = || {
        rowless_receipt::decision(rowless_receipt::ReceiptDecisionInput {
            provider: &provider,
            channel_id: channel,
            current_msg_id: MessageId::new(snapshot.old_anchor),
            watcher_owner_channel_id: owner_channel,
            entry_was_rowless: true,
            codex_tui_terminal_range: snapshot.admitted.as_ref(),
            tmux_last_offset: snapshot.tmux_last_offset,
            inflight_state: &snapshot.local,
            full_response: &snapshot.full_response,
        })
    };
    let mut held_lease = None;
    let mut notice_refused = false;
    if !retire_tui_body
        && !o_owns_body
        && !snapshot.archive_on_settle
        && !(tui_notice && snapshot.notice_post_attempted)
        && snapshot.delivery_receipts.len() != chunks.len()
        && decision() != rowless_receipt::TerminalReceiptDisposition::AlreadyDelivered
    {
        // Reuse the row's existing owner contract. A foreign row is never A's
        // owner; the shared lease still protects a concurrent live publisher.
        if load_inflight_state_read_only(&provider, snapshot.local.channel_id).is_some_and(|row| {
            InflightTurnIdentity::from_state(&snapshot.local).matches_state(&row)
                && row.turn_nonce == snapshot.local.turn_nonce
                && row.effective_relay_owner_kind() != RelayOwnerKind::None
        }) {
            return Ok(false);
        }
        let lease = bridge_delivery_lease_for_inflight(
            shared,
            owner_channel,
            shared.restart.current_generation,
            &snapshot.local,
            snapshot.tmux_last_offset,
        );
        if matches!(lease, BridgeLeaseAcquire::Skip) {
            return Ok(false);
        }
        // Recheck after acquiring; an actor may have completed just before this
        // lease became available. NoRange remains the existing honest exemption.
        if decision() != rowless_receipt::TerminalReceiptDisposition::AlreadyDelivered {
            // Checkpoint every ACK under the same source lease and custody lock.
            let census = BodySource::from_state(&snapshot.local);
            let (snap, chunks) = (&mut *snapshot, &chunks);
            let post = move || async move {
                if tui_notice {
                    // An ambiguous POST can outlive Discord's nonce deduplication.
                    snap.notice_post_attempted = true;
                    let value = serde_json::to_value(&*snap).map_err(|e| e.to_string())?;
                    if let Err(error) = checkpoint.persist(&value) {
                        snap.notice_post_attempted = false;
                        return Err(error);
                    }
                }
                for (index, chunk) in chunks.iter().enumerate().skip(snap.delivery_receipts.len()) {
                    let id = if tui_notice {
                        let nonce = notice_nonce(snap, index);
                        match BodySource::inherited()
                            .observe(
                                BodySite::BridgeForeignTerminal,
                                BodyOffer::NonBody,
                                gateway.send_notice_with_nonce(channel, chunk, &nonce),
                            )
                            .await
                        {
                            Ok(id) => id,
                            Err(ClassifiedOutboundPostError::Transient(error)) => {
                                return Err(error);
                            }
                            Err(ClassifiedOutboundPostError::Permanent(error)) => {
                                tracing::warn!(channel = channel.get(), %error, "terminal guidance refused");
                                return Ok(true);
                            }
                        }
                    } else {
                        BodySource::inherited()
                            .observe(
                                BodySite::BridgeForeignTerminal,
                                BodyOffer::Recovered,
                                TurnGateway::send_message(gateway, channel, chunk),
                            )
                            .await?
                    };
                    if super::super::headless_delivery::is_synthetic_headless_message_id(id) {
                        return Err("terminal POST returned no real Discord receipt".into());
                    }
                    snap.delivery_receipts.push(id.get());
                    let value = serde_json::to_value(&*snap).map_err(|e| e.to_string())?;
                    checkpoint.persist(&value)?;
                }
                Ok::<bool, String>(false)
            };
            let site = BodySite::BridgeForeignTerminal;
            match census
                // Guidance is chrome and sends without an answer claim.
                .observe(
                    site,
                    offer,
                    claim_then_send_at(site, (!tui_notice).then_some(claim), post),
                )
                .await
            {
                Ok(BodySend::Sent(posted)) => notice_refused = posted?,
                Ok(BodySend::OwnedByO) => o_owns_body = true,
                Err(_) => return Ok(false),
            }
        }
        held_lease = Some(lease);
    }
    #[cfg(unix)]
    if o_owns_body {
        super::super::super::outbound::completed_turn_ledger::o_pending::capture(
            &provider,
            &snapshot.local,
        )
        .await;
    }
    // Preserve incomplete publication evidence when settlement releases custody.
    snapshot.archive_on_settle |= notice_refused
        || snapshot.delivery_receipts.len() < chunks.len()
            && ((tui_notice && snapshot.notice_post_attempted)
                || (retire_tui_body && !snapshot.delivery_receipts.is_empty()));
    if !o_owns_body
        && !tui_notice
        && snapshot.delivery_receipts.len() == chunks.len()
        && let Some(admitted) = snapshot.admitted.as_ref()
        && let Some(message_id) = snapshot.delivery_receipts.last()
        && admitted.identity.matches_state(&snapshot.local)
        && admitted.result == snapshot.full_response
        && rowless_receipt::source_matches_episode(
            &admitted.source,
            &provider,
            &snapshot.local,
            owner_channel,
            channel,
        )
    {
        crate::services::tmux_common::with_tmux_source_authority(
            &admitted.source.tmux_session_name,
            |authority| {
                if admitted.source_receipt_is_live(authority) {
                    dr::record_historical_pinned_delivery(&admitted.source, *message_id)
                } else {
                    Ok(())
                }
            },
        )?;
    }
    drop(held_lease);
    if snapshot.cancelled {
        return Ok(!cancel_prompt_replace::settle_cancelled_episode_work(
            shared,
            snapshot.dispatch_id.as_deref(),
            &snapshot.cancel_source,
            &mut snapshot.children,
        )
        .await);
    }
    let dispatch_requires_settlement = delivery_epilogue::settle_terminal_dispatch(
        delivery_epilogue::TerminalDispatchSettlement {
            shared,
            dispatch_id: snapshot.dispatch_id.as_deref(),
            adk_cwd: snapshot.adk_cwd.as_deref(),
            full_response: &snapshot.full_response,
            should_complete: snapshot.should_complete,
            should_fail: snapshot.should_fail,
            committed: true,
            preserve: false,
            resume_failure: snapshot.resume_failure,
            recovery_retry: snapshot.recovery_retry,
        },
    )
    .await;
    if !dispatch_requires_settlement {
        return Ok(true);
    }
    let Some(dispatch_id) = snapshot.dispatch_id.as_deref() else {
        return Ok(true);
    };
    let status = if let Some(pool) = shared.pg_pool.as_ref() {
        sqlx::query_scalar::<_, String>("SELECT status FROM task_dispatches WHERE id=$1")
            .bind(dispatch_id)
            .fetch_optional(pool)
            .await
            .map_err(|e| e.to_string())?
    } else {
        super::super::completion_guard::fetch_dispatch_snapshot(shared.api_port, dispatch_id)
            .await
            .map(|s| s.status)
    };
    Ok(
        status
            .is_some_and(|status| matches!(status.as_str(), "completed" | "failed" | "cancelled")),
    )
}

/// The same custody chunk always carries the same Discord nonce across restarts.
fn notice_nonce(snapshot: &RetrySnapshot, index: usize) -> String {
    use sha2::{Digest, Sha256};
    let key = format!(
        "{}:{}:{}:{index}",
        snapshot.channel_id,
        snapshot.old_anchor,
        snapshot.local.turn_nonce.as_deref().unwrap_or_default()
    );
    let digest = format!("{:x}", Sha256::digest(key.as_bytes()));
    format!("adkft{}", &digest[..20])
}

/// Render the existing cancellation/restart terminal body independently of its
/// transport, so a detached episode can POST it without touching a foreign card.
pub(super) fn cancelled_terminal_response(
    full_response: &str,
    response_sent_offset: usize,
    restart_mode: Option<crate::domain::lifecycle::InflightRestartMode>,
    banner: &crate::services::discord::session_banner::DiscordTurnSessionBanner<'_>,
) -> String {
    let remaining_response = response_portion_after_offset(full_response, response_sent_offset);
    let response = if let Some(restart_mode) = restart_mode {
        handoff_interrupted_message(restart_mode, remaining_response)
    } else if remaining_response.trim().is_empty() {
        "[Stopped]".to_string()
    } else {
        banner.format_discord_body(remaining_response)
    };
    banner.prefix(response_sent_offset == 0, response)
}

#[cfg(all(test, unix))]
#[path = "foreign_o_settlement_tests.rs"]
mod o_settlement_tests;
