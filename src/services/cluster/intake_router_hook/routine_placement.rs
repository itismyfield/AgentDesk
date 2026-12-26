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
    resolve_channel(pool, provider, channel, gateway, new_thread).await
}
pub(super) async fn resolve_channel(
    pool: &PgPool,
    provider: &str,
    channel: &str,
    gateway: &str,
    new_thread: bool,
) -> Result<Option<String>, sqlx::Error> {
    let home = if new_thread {
        None
    } else {
        crate::db::channel_home_preferences::read(
            pool,
            &owner_record::OwnerIdentity::new(provider, channel),
        )
        .await?
        .and_then(|p| p.home_instance_id)
    };
    let ctx = Placement {
        mode: IntakeRoutingMode::Enforce,
        provider,
        channel_id: channel,
        policy_channel_id: channel,
        leader_instance_id: gateway,
        node_override_instance_id: home.as_deref(),
        preserve_on_cancel: true,
        ..Default::default()
    };
    Ok(match resolve_target(pool, &ctx, !new_thread).await {
        Ok((_, Destination::Remote(target, ..)))
            if channel
                .parse()
                .ok()
                .and_then(|channel| intake_route::configured_home(provider, channel))
                .is_none_or(|(_, home, _)| home == target) =>
        {
            Some(target)
        }
        Ok((_, Destination::Local(_)))
        | Err(IntakeRouterDecision::RanLocal {
            reason: RanLocalReason::AgentHasNoPreference,
        }) => Some(gateway.into()),
        _ => None,
    })
}

pub async fn command_target(
    pool: &PgPool,
    provider: &str,
    [channel, policy_channel]: [u64; 2],
    node: Option<String>,
) -> Result<Option<String>, IntakeBlockedReason> {
    let writer = intake_route::remote_writer(provider, channel);
    let node = writer.map(|writer| writer.owner).or(node);
    let ctx = Placement {
        mode: IntakeRoutingMode::Enforce,
        provider,
        channel_id: &channel.to_string(),
        policy_channel_id: &policy_channel.to_string(),
        node_override_instance_id: node.as_deref(),
        command: true,
        ..Default::default()
    };
    match resolve_target(pool, &ctx, true).await {
        Ok((_, Destination::Remote(node, ..))) => Ok(Some(node)),
        Err(IntakeRouterDecision::Blocked { reason }) => match reason {
            IntakeBlockedReason::RemoteOWriter { owner_instance_id } => Ok(Some(owner_instance_id)),
            reason => Err(reason),
        },
        _ => Ok(None),
    }
}
