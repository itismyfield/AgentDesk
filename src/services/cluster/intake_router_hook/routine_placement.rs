use super::*;

pub async fn routine_execution_target(
    pool: &PgPool,
    provider: &str,
    channel: &str,
    gateway: &str,
    new_thread: bool,
) -> Result<Option<String>, sqlx::Error> {
    let mode = effective_intake_routing_config().mode;
    if let Some(target) =
        o_input::fallback_route::routine_target(pool, provider, channel, gateway, new_thread)
            .await?
    {
        return Ok(target);
    }
    if matches!(
        intake_route::route_text(provider, channel),
        IntakeRoute::Hold(_)
    ) {
        return Ok(None);
    }
    if mode != IntakeRoutingMode::Enforce {
        return Ok(Some(gateway.to_owned()));
    }
    let ctx = IntakeRouterContext {
        mode,
        leader_instance_id: gateway,
        provider,
        channel_id: channel,
        policy_channel_id: channel,
        user_msg_id: "",
        replay_source_message_ids: None,
        request_owner_id: "",
        request_owner_name: None,
        user_text: "",
        reply_context: None,
        has_reply_boundary: false,
        dm_hint: None,
        turn_kind: "",
        merge_consecutive: false,
        reply_to_user_message: false,
        defer_watcher_resume: false,
        wait_for_completion: false,
        preserve_on_cancel: true,
        node_override_instance_id: None,
        has_nonportable_uploads: false,
        attachment_refs: &[],
    };
    use ObservedIntakeOutcome::WouldAssignNoOwnerToTarget;
    Ok(
        match route_intake(
            pool,
            &ctx,
            if new_thread {
                PlacementPurpose::RoutineThread
            } else {
                PlacementPurpose::RoutineChannel
            },
        )
        .await
        {
            IntakeRouterDecision::RanLocal {
                reason:
                    RanLocalReason::DbErrorFellBackToLocal { .. } | RanLocalReason::NoAgentForChannel,
            } => None,
            IntakeRouterDecision::RanLocal { .. } => Some(gateway.to_owned()),
            IntakeRouterDecision::Observed {
                outcome: WouldAssignNoOwnerToTarget { target_instance_id },
            } => Some(target_instance_id),
            _ => None,
        },
    )
}
