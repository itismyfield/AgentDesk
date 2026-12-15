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

pub(super) async fn settle(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    (state, boot): (
        &inflight::InflightTurnState,
        &mut receipt_settle::BootReceipts,
    ),
    shadow: Option<crate::services::tui_o::shadow::ShadowProvider>,
    report: Option<&RestartCompletionReport>,
    (path, confirmed_end): (&str, u64),
) {
    use crate::db::turns::TerminalOutcome::Failed;
    let pool = shared.pg_pool.as_ref();
    let channel = ChannelId::new(state.channel_id);
    let Ok(owned) = completion_delivery::captured_o_body(state) else {
        return;
    };
    let delivery = if let Some(shadow) = shadow {
        let notice = restart_notice::interrupt(
            http,
            shared,
            state,
            channel,
            shadow,
            "",
            owned.then_some(provider),
        )
        .await;
        if notice == RecoveryRelayOutcome::SettlementPending {
            return;
        }
        if !owned
            && ((state.owes_origin_receipt() && pool.is_none())
                || !receipt_settle::record(pool, state, Failed, chrono::Utc::now()).await)
        {
            return;
        }
        notice
    } else if owned {
        let handoff = completion_delivery::delegate_captured_recovery_body(provider, state).await;
        if !handoff.outcome.delivered() {
            return;
        }
        handoff.outcome
    } else {
        let answer = jsonl_extract::legacy_body_from_output(
            &state.full_response,
            Some(path),
            state.last_offset,
        );
        let text = if answer.trim().is_empty() {
            RECOVERED_WITHOUT_TEXT.to_owned()
        } else {
            formatting::format_for_discord_with_provider(&answer, provider)
        };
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
        if !should_advance_recovery_dispatch_after_relay(outcome.delivered()) {
            tracing::warn!(%channel, "recovery: downtime relay failed, keeping row");
            return;
        }
        analytics_transcript::settle_recovered_answer(pool, state, &answer).await;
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
            outcome,
            analytics,
        )
        .await;
        outcome
    };

    if owned || shadow.is_some() {
        boot.handled(state);
    }
    let reason = if delivery.delivered() {
        COMPLETED
    } else {
        "recovery_interrupted_during_downtime"
    };
    finish_recovered_turn_mailbox(shared, provider, channel, reason).await;
    if delivery.delivered() {
        inflight::clear_inflight_state_for_reconcile(provider, state);
    } else if inflight::GuardedClearOutcome::for_downtime(provider, state)
        != inflight::GuardedClearOutcome::Cleared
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
