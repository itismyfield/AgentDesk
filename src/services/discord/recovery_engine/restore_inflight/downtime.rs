use super::super::*;
use crate::services::discord::internal_api::DispatchUpdateOutcome;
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
    state: &inflight::InflightTurnState,
    shadow: Option<crate::services::tui_o::shadow::ShadowProvider>,
    report: Option<&RestartCompletionReport>,
    (path, confirmed_end): (&str, u64),
) {
    use crate::db::turns::TerminalOutcome::Failed;
    let pool = shared.pg_pool.as_ref();
    let channel = ChannelId::new(state.channel_id);
    let mut answer = extract_response_from_output(path, state.last_offset);
    if answer.trim().is_empty() {
        answer.clone_from(&state.full_response);
    }
    let delivery = if let Some(shadow) = shadow {
        let Ok(owned) = completion_delivery::o_owns_recovery_body(state, state.channel_id) else {
            return;
        };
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
    } else {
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
        outcome
    };

    let dispatch = match state
        .dispatch_id
        .clone()
        .or_else(|| parse_dispatch_id(&state.user_text))
    {
        Some(id) => Some(id),
        None => lookup_pending_dispatch_for_thread(shared.api_port, state.channel_id).await,
    };
    let evidence = if delivery.delivered() || dispatch.is_some() {
        let analytics = extract_turn_analytics_from_output(
            path,
            state.turn_start_offset.unwrap_or(state.last_offset),
        );
        persist_recovered_transcript(
            pool,
            provider,
            state,
            dispatch.as_deref(),
            &answer,
            delivery,
            analytics,
        )
        .await
    } else {
        false
    };
    if let Some(did) = dispatch.as_deref()
        && (!evidence || !complete_dispatch(shared, did).await)
    {
        tracing::warn!(%channel, did, evidence, "recovery: dispatch incomplete, keeping row and report");
        return;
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

async fn complete_dispatch(shared: &SharedData, did: &str) -> bool {
    let engine = shared.policy.engine.as_ref();
    let context = serde_json::json!({"agent_response_present": true});
    for attempt in 1..=3 {
        if let Some(engine) = engine {
            match crate::dispatch::finalize_dispatch_with_backends(
                engine,
                did,
                COMPLETED,
                Some(&context),
            ) {
                Ok(_) => {
                    turn_bridge::queue_dispatch_followup_with_handles(
                        shared.pg_pool.as_ref(),
                        did,
                        COMPLETED,
                    )
                    .await;
                    return true;
                }
                Err(error) => {
                    tracing::warn!(did, attempt, %error, "recovery: finalize_dispatch failed")
                }
            }
        } else {
            let payload = crate::services::dispatches::UpdateDispatchBody {
                status: Some("completed".to_string()),
                result: Some(
                    serde_json::json!({"agent_response_present": true, "completion_source": COMPLETED}),
                ),
                allowed_from: None,
            };
            match internal_api::update_dispatch(did, payload).await {
                Ok(DispatchUpdateOutcome::Updated(_)) => return true,
                Ok(DispatchUpdateOutcome::Conflict { body }) => {
                    tracing::info!(did, response = %body, "recovery: dispatch already terminal");
                    return true;
                }
                Err(error) => {
                    tracing::warn!(did, attempt, %error, "recovery: dispatch update failed")
                }
            }
        }
        if attempt < 3 {
            tokio::time::sleep(recovery_retry_backoff(attempt)).await;
        }
    }
    let fallback = serde_json::json!({
        "agent_response_present": true,
        "completion_source": "recovery_db_fallback",
        "needs_reconcile": true,
    });
    let completed = turn_bridge::runtime_db_fallback_complete_with_result(did, &fallback);
    if completed && engine.is_some() {
        turn_bridge::queue_dispatch_followup_with_handles(
            shared.pg_pool.as_ref(),
            did,
            "recovery_completed_during_downtime_fallback",
        )
        .await;
    }
    completed
}
