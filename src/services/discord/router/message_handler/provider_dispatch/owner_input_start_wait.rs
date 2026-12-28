use super::{
    ChannelId, ChannelMailboxHandle, Front, FrontClaim, Shared, Value, owned_busy::dead_bound,
};
use crate::services::discord::queue_io::input_owner::refusal::{Attempt, Cause, Failure, NoKey};

pub(super) async fn checked_context(
    shared: &Shared,
    (channel, io): (ChannelId, &crate::services::discord::shared_state::TurnIo),
    mailbox: &ChannelMailboxHandle,
    front: &Front,
) -> Result<Option<Value>, Failure> {
    let Some(ticket) = front.0.clone() else {
        return Ok(None);
    };
    let kept = mailbox
        .v2_admission_context(front.1.clone(), ticket)
        .await
        .map_err(Failure::before_key)?;
    if let Some(context) = kept
        .as_ref()
        .filter(|context| context["origin"] == "routine")
    {
        use super::super::super::turn_context::retired_dm_target;
        let retired = retired_dm_target(context) || retired_dm_target(&context["metadata"]);
        let reason = if retired {
            Some("DM routine targets are retired".to_string())
        } else {
            routine_provider_mismatch(shared, channel, io, context).await
        };
        let Some(reason) = reason else {
            return Ok(kept);
        };
        let claim = super::claim_turn(mailbox, front.1.message_id, front)
            .await?
            .ok_or_else(|| Failure::veto(NoKey::new(Cause::FrontChanged, "front_not_granted")))?;
        mailbox
            .reject_queued_routine(
                (claim.front().clone(), claim.number()),
                context.clone(),
                reason,
            )
            .await
            .map_err(Failure::before_key)?;
        return Err(Failure::before_key(if retired {
            "routine_dm_retired"
        } else {
            "routine_provider_mismatch"
        }));
    }
    Ok(kept)
}

async fn routine_provider_mismatch(
    shared: &Shared,
    channel: ChannelId,
    io: &crate::services::discord::shared_state::TurnIo,
    context: &Value,
) -> Option<String> {
    use crate::services::discord::session_runtime::read_thread_parent;
    use crate::services::routines::provider_choice::AgentProviderChannels;
    if context["origin"] != "routine"
        || context["source"] != "routine"
        || context["discord_thread_id"].as_str()?.parse::<u64>().ok()? != channel.get()
    {
        return None;
    }
    let pool = shared.pg_pool.as_ref()?;
    let agent = context["agent_id"].as_str()?;
    let parent = read_thread_parent(io, channel).await.ok()??;
    let (provider, _) = AgentProviderChannels::load(pool, agent)
        .await
        .ok()?
        .registered_parent(parent.get(), None)?;
    (provider != shared.provider).then(|| {
        format!(
            "routine thread {channel} provider mismatch: mailbox={} parent={}",
            shared.provider.as_str(),
            provider.as_str(),
        )
    })
}

pub(super) async fn recover_dead(
    shared: &Shared,
    channel: ChannelId,
    context: &Value,
    recovery: &super::super::start_failure::MissingRecovery,
) -> Result<(), dead_bound::DeadBound> {
    use dead_bound::DeadBound::{Refused, Retry};
    if super::InputOrigin::from_context(Some(context)) == super::InputOrigin::RestartSeed {
        return Ok(());
    }
    let provider = &shared.provider;
    let key =
        crate::services::discord::adk_session::turn_session_key(shared, channel, provider).await;
    let host = crate::services::turn_host::for_observation(
        shared.pg_pool.as_ref(),
        provider,
        channel.get(),
        key.as_deref(),
    )
    .await;
    if dead_bound::record(&host)
        .is_some_and(crate::services::hosted_launch::retire::recovered_missing)
    {
        recovery.mark();
    }
    let Some(alive) = dead_bound::execution_alive(&host) else {
        return Ok(());
    };
    if tokio::task::spawn_blocking(alive)
        .await
        .map_err(|e| Retry(e.to_string()))?
    {
        return Ok(());
    }
    let (logical, _) =
        super::super::super::headless_turn::owner_start_pane(shared, channel, context)
            .await
            .map_err(|_| Retry("channel name unavailable".into()))?
            .ok_or_else(|| Refused("channel execution unavailable".into()))?;
    let mailbox = shared.mailbox(channel);
    let at = (provider, channel, key.as_deref(), logical.as_str());
    dead_bound::recover(
        shared,
        at,
        &host,
        &mailbox,
        dead_bound::LeaseRef::Acquire,
        || recovery.mark(),
    )
    .await
}

pub(super) async fn reject(
    shared: &Shared,
    channel: ChannelId,
    (mailbox, claim): (&ChannelMailboxHandle, &FrontClaim),
    reason: String,
    recovery: super::super::start_failure::MissingRecovery,
) -> Attempt {
    use super::super::start_failure;
    tracing::info!(channel_id = channel.get(), %reason, "start refused: Bound execution unrecoverable");
    let failure = start_failure::Failure::claimed(mailbox, claim).with_recovery(recovery);
    failure
        .fail(Some(shared.clone()), channel, reason)
        .await
        .map_err(Failure::before_key)?;
    Err(Failure::before_key(start_failure::RECOVERY_REFUSED))
}
