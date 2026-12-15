use super::super::*;
use crate::services::discord::outbound::restart_report_types::RestartCompletionReport;

const COMPLETED: &str = "recovery_completed_during_downtime";

pub(super) fn load(
    shared: &SharedData,
    provider: &ProviderKind,
    row: &inflight::InflightTurnState,
    tui: bool,
) -> Option<crate::services::discord::shared_state::RestartRestore> {
    if tui && row.restart_attempt.is_none() {
        return Some(Default::default());
    }
    let restore = (shared.runtime_ports.load_restart_report)(provider, row);
    (!tui || (restore.committed && row.resumable_downtime(runtime_store::process_generation())))
        .then_some(restore)
}

fn clear_reconciled_row(provider: &ProviderKind, state: &inflight::InflightTurnState) -> bool {
    inflight::clear_inflight_state_for_reconcile(provider, state)
        == inflight::ReconcileClearOutcome::Delegated(inflight::GuardedClearOutcome::Cleared)
}

pub(super) async fn clear_writer_handoff(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    channel: ChannelId,
    report: Option<(&RestartCompletionReport, bool)>,
) {
    let cleared = if state.restart_mode.is_some() && report.is_some_and(|(_, committed)| committed)
    {
        inflight::GuardedClearOutcome::for_downtime(provider, state, |row| {
            row.downtime_attempt_before(runtime_store::process_generation())
                && completion_delivery::o_owns_recovery_body(row, row.channel_id) == Ok(true)
        }) == inflight::GuardedClearOutcome::Cleared
    } else {
        clear_reconciled_row(provider, state)
    };
    if cleared {
        if let Some((report, _)) = report {
            (shared.runtime_ports.clear_loaded_restart_report)(Some(report));
        }
        finish_recovered_turn_mailbox(shared, provider, channel, COMPLETED).await;
        crate::services::discord::queue_io::input_owner::closed::closed(
            shared, provider, channel, COMPLETED,
        );
    }
}

pub(super) async fn settle(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    shadow: Option<crate::services::tui_o::shadow::ShadowProvider>,
    (report, committed): (Option<&RestartCompletionReport>, bool),
    (path, confirmed_end): (&str, u64),
) {
    use crate::db::turns::TerminalOutcome;
    let pool = shared.pg_pool.as_ref();
    let channel = ChannelId::new(state.channel_id);
    let mut answer = extract_response_from_output(path, state.last_offset);
    if answer.trim().is_empty() {
        answer.clone_from(&state.full_response);
    }
    let (delivery, quiet_tui_completion) = if let Some(shadow) = shadow {
        let Ok(owned) = completion_delivery::o_owns_recovery_body(state, state.channel_id) else {
            return;
        };
        let already_delivered = state.terminal_delivery_completed();
        let receipt = if already_delivered || answer.trim().is_empty() {
            receipt_settle::body_outcome(&answer)
        } else {
            TerminalOutcome::Failed
        };
        let notice = if owned || receipt != TerminalOutcome::Failed {
            if !restart_notice::capture(state, owned.then_some(provider)).await {
                return;
            }
            tracing::info!(
                channel_id = channel.get(),
                provider = provider.as_str(),
                turn_nonce = state.turn_nonce.as_deref(),
                owned,
                already_delivered,
                confirmed_end,
                "downtime result settled without a notice"
            );
            RecoveryRelayOutcome::NoticeOnly
        } else {
            let outcome =
                restart_notice::interrupt(http, shared, state, channel, shadow, "", None).await;
            if outcome == RecoveryRelayOutcome::SettlementPending {
                return;
            }
            outcome
        };
        if !owned
            && ((state.owes_origin_receipt() && pool.is_none())
                || !receipt_settle::record(pool, state, receipt, chrono::Utc::now()).await)
        {
            return;
        }
        (notice, owned || receipt != TerminalOutcome::Failed)
    } else {
        let text = formatting::format_for_discord_with_provider(&answer, provider);
        let context = RecoveryDeliveryContext::from_state(
            shared,
            provider,
            state,
            Some((state.last_offset, confirmed_end)),
            shared.restart.current_generation,
        );
        let outcome = relay_recovery_body_to_placeholder(
            http,
            shared,
            state,
            channel,
            optional_message_id(state.current_msg_id),
            &text,
            context.as_ref(),
        )
        .await;
        if outcome == RecoveryRelayOutcome::NoticeOnly {
            let report = report.map(|report| (report, committed));
            clear_writer_handoff(shared, provider, state, channel, report).await;
            return;
        }
        if !should_advance_recovery_dispatch_after_relay(outcome.delivered()) {
            tracing::warn!(%channel, "recovery: downtime relay failed, keeping row");
            return;
        }
        analytics_transcript::settle_recovered_answer(shared.pg_pool.as_ref(), state, &answer)
            .await;
        if !complete_recovery_visible_turn(
            http,
            shared,
            provider,
            state,
            false,
            "completed_during_downtime",
        )
        .await
        .should_proceed()
        {
            tracing::warn!(%channel, "recovery: downtime visible completion deferred");
            return;
        }
        (outcome, false)
    };

    if delivery.delivered() {
        let analytics = extract_turn_analytics_from_output(
            path,
            state.turn_start_offset.unwrap_or(state.last_offset),
        );
        persist_recovered_transcript(
            pool,
            provider,
            state,
            state.dispatch_id.as_deref(),
            &answer,
            delivery,
            analytics,
        )
        .await;
    }

    let reason = if delivery.delivered() || quiet_tui_completion {
        COMPLETED
    } else {
        "recovery_interrupted_during_downtime"
    };
    finish_recovered_turn_mailbox(shared, provider, channel, reason).await;
    if delivery.delivered() {
        clear_reconciled_row(provider, state);
    } else if inflight::GuardedClearOutcome::for_downtime(provider, state, |row| {
        row.resumable_downtime(runtime_store::process_generation())
    }) != inflight::GuardedClearOutcome::Cleared
    {
        return;
    }
    (shared.runtime_ports.clear_loaded_restart_report)(report);
    if delivery == RecoveryRelayOutcome::NoticeOnly {
        crate::services::discord::queue_io::input_owner::closed::closed(
            shared, provider, channel, reason,
        );
    }
}
