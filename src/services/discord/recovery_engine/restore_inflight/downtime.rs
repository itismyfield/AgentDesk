use super::super::*;
use crate::services::discord::internal_api::DispatchUpdateOutcome;
use crate::services::discord::outbound::restart_report_types::RestartCompletionReport;

const COMPLETED: &str = "recovery_completed_during_downtime";

pub(super) async fn settle(
    http: &Arc<serenity::Http>,
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    state: &inflight::InflightTurnState,
    report: &RestartCompletionReport,
    (path, confirmed_end): (&str, u64),
) {
    let channel = ChannelId::new(state.channel_id);
    let mut answer = extract_response_from_output(path, state.last_offset);
    if answer.trim().is_empty() {
        answer.clone_from(&state.full_response);
    }
    let delivery = if let Some(shadow) = restart_notice::downtime_provider(provider, state, report)
    {
        let Ok(owned) = completion_delivery::o_owns_recovery_body(state, state.channel_id) else {
            return;
        };
        restart_notice::schedule(
            http,
            shared,
            state,
            channel,
            shadow,
            "",
            owned.then_some(provider),
        )
        .await;
        RecoveryRelayOutcome::NoticeOnly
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

    let dispatch = parse_dispatch_id(&state.user_text).or(lookup_pending_dispatch_for_thread(
        shared.api_port,
        state.channel_id,
    )
    .await);
    let evidence = if shared.pg_pool.is_some() && (delivery.delivered() || dispatch.is_some()) {
        let dispatch_id = dispatch.as_deref().or(state.dispatch_id.as_deref());
        if let Some(user) = optional_message_id(state.user_msg_id) {
            let (session, usage) = extract_turn_analytics_from_output(
                path,
                state.turn_start_offset.unwrap_or(state.last_offset),
            );
            turn_bridge::persist_turn_analytics_row_with_handles(
                shared.pg_pool.as_ref(),
                provider,
                channel,
                user,
                resolve_role_binding(channel, state.channel_name.as_deref()).as_ref(),
                dispatch_id,
                state.session_key.as_deref(),
                session.as_deref().or(state.session_id.as_deref()),
                state,
                usage.unwrap_or_default(),
                recovered_turn_duration_ms(Some(&state.started_at)).unwrap_or(0),
            );
        }
        analytics_transcript::persist_transcript_evidence(
            shared.pg_pool.as_ref(),
            provider,
            state,
            dispatch_id,
            &answer,
            delivery,
        )
        .await
    } else {
        !answer.trim().is_empty()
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
    let cleared = inflight::clear_inflight_state_for_reconcile(provider, state);
    if delivery.delivered()
        || matches!(
            cleared,
            inflight::ReconcileClearOutcome::Delegated(inflight::GuardedClearOutcome::Cleared)
        )
    {
        (shared.runtime_ports.clear_loaded_restart_report)(Some(report));
        if delivery == RecoveryRelayOutcome::NoticeOnly {
            crate::services::discord::queue_io::input_owner::closed::closed(
                shared, provider, channel, reason,
            );
        }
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
