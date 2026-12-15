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

pub(super) enum Drained<'a> {
    OwnedOutput,
    Restart(
        Option<crate::services::tui_o::shadow::ShadowProvider>,
        (Option<&'a RestartCompletionReport>, bool),
        (&'a str, u64),
    ),
}

pub(super) async fn settle(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    boot: &mut receipt_settle::BootReceipts,
    drained: Drained<'_>,
) {
    use crate::db::turns::TerminalOutcome::Failed;
    use Drained::{OwnedOutput, Restart};
    let pool = shared.pg_pool.as_ref();
    let channel = ChannelId::new(state.channel_id);
    let Ok(owned) = (match drained {
        OwnedOutput => Ok(true),
        Restart(..) => completion_delivery::captured_o_body(state),
    }) else {
        return;
    };
    let reason = if owned {
        let handoff = completion_delivery::delegate_captured_recovery_body(shared, state).await;
        if !handoff.outcome.delivered() {
            return;
        }
        match drained {
            OwnedOutput => "recovery_output_completed",
            Restart(..) => COMPLETED,
        }
    } else {
        let Restart(shadow, _, (path, confirmed_end)) = drained else {
            return;
        };
        let answer = jsonl_extract::legacy_body_from_output(
            &state.full_response,
            Some(path),
            state.last_offset,
        );
        if let Some(shadow) = shadow {
            let receipt = if state.terminal_delivery_completed() || answer.trim().is_empty() {
                receipt_settle::body_outcome(&answer)
            } else {
                Failed
            };
            if receipt == Failed
                && restart_notice::interrupt(http, shared, state, channel, shadow, "", false).await
                    == RecoveryRelayOutcome::SettlementPending
            {
                return;
            }
            if (state.owes_origin_receipt() && pool.is_none())
                || !receipt_settle::record(pool, state, receipt, chrono::Utc::now()).await
            {
                return;
            }
            if receipt == Failed {
                "recovery_interrupted_during_downtime"
            } else {
                COMPLETED
            }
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
            COMPLETED
        }
    };

    let shadow = matches!(drained, Restart(Some(_), ..));
    if owned || shadow {
        completion_delivery::mark_handoff(boot, state);
        let cleared = if shadow
            || (state.restart_mode.is_some() && matches!(drained, Restart(_, (_, true), _)))
        {
            inflight::GuardedClearOutcome::for_downtime(provider, state, |row| {
                let current = runtime_store::process_generation();
                if owned {
                    row.downtime_attempt_before(current)
                        && completion_delivery::captured_o_body(row) == Ok(true)
                } else {
                    row.resumable_downtime(current)
                }
            }) == inflight::GuardedClearOutcome::Cleared
        } else {
            inflight::clear_inflight_state_for_reconcile(provider, state)
                == inflight::ReconcileClearOutcome::Delegated(
                    inflight::GuardedClearOutcome::Cleared,
                )
        };
        if !cleared {
            return;
        }
    } else {
        inflight::clear_inflight_state_for_reconcile(provider, state);
    }
    finish_recovered_turn_mailbox(shared, provider, channel, reason).await;
    if let Restart(_, (report, _), _) = drained {
        (shared.runtime_ports.clear_loaded_restart_report)(report);
    }
    if owned || shadow {
        crate::services::discord::queue_io::input_owner::closed::closed(
            shared, provider, channel, reason,
        );
    }
}
