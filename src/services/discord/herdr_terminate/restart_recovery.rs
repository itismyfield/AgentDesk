//! Completes only a positively ended predecessor, without sending any terminal mutation.
use super::http_force::Expected;
use super::*;
use crate::services::session_host::operation_policy::terminate_enabled;
use crate::services::session_host::registry;

pub async fn expected_for_restart(
    shared: &Arc<SharedData>,
    record: &HostedExecution,
    dispatch: Option<String>,
) -> Result<Expected, TerminationResult> {
    let provider = ProviderKind::from_str(&record.owner.provider)
        .ok_or_else(|| TerminationResult::Refused("unknown provider".into()))?;
    let channel = record
        .owner
        .channel_id
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .map(ChannelId::new)
        .ok_or_else(|| TerminationResult::Refused("unknown channel".into()))?;
    let captured = capture_turn(shared, &provider, channel)
        .await
        .map_err(TerminationResult::Refused)?;
    Ok(Expected {
        owner: record.owner.clone(),
        captured_dispatch: captured.as_ref().and_then(|turn| turn.dispatch_id.as_ref())
            == dispatch.as_ref(),
        dispatch,
    })
}

/// `None` is a positively confirmed live execution; only the command may then request termination.
pub async fn recover_ended(
    request: OperatorTerminate,
    expected: Expected,
    shared: Arc<SharedData>,
    pool: &PgPool,
) -> Result<Option<RetiredExclusion>, TerminationResult> {
    recover_ended_with_transition(request, expected, shared, pool, &mut None).await
}

pub async fn recover_ended_with_transition(
    request: OperatorTerminate,
    expected: Expected,
    shared: Arc<SharedData>,
    pool: &PgPool,
    transition: &mut Option<tokio::sync::OwnedMutexGuard<()>>,
) -> Result<Option<RetiredExclusion>, TerminationResult> {
    use TerminationResult::{Indeterminate, Refused};
    let idle_only = transition.is_some();
    if !terminate_enabled() {
        return Err(TerminationResult::Disabled);
    }
    let row = load(pool, &request.session_key).await?;
    let HostedRecord::Known(record) = &row.record else {
        return Err(Refused("unknown restart execution".into()));
    };
    if record.owner != expected.owner
        || record.execution_nonce != request.execution_nonce
        || record.owner.discord_token_hash != shared.token_hash
        || Some(record.owner.owner_node.clone()) != crate::config::session_hosts::local_node()
        || record
            .location
            .as_ref()
            .is_none_or(|at| at.execution_node != record.owner.owner_node)
    {
        return Err(Refused("restart execution identity differs".into()));
    }
    let provider = ProviderKind::from_str(&record.owner.provider)
        .ok_or_else(|| Refused("unknown provider".into()))?;
    let channel = record
        .owner
        .channel_id
        .parse::<u64>()
        .ok()
        .filter(|id| *id != 0)
        .map(ChannelId::new)
        .ok_or_else(|| Refused("unknown channel".into()))?;
    let retired = record.state == HostedState::Retired;
    let core = CoreExecution::of(record).is_some();
    let target = if retired || core {
        None
    } else {
        let target = herdr_endpoints().target(record);
        Some(target.ok_or_else(|| Refused("missing launch evidence".into()))?)
    };
    if core || !retired {
        match execution_end((**record).clone()).await {
            ExecutionEnd::Ended => {}
            ExecutionEnd::ProviderAlive => return Err(TerminationResult::ProviderSurvivedClose),
            ExecutionEnd::Unconfirmed => {
                let live = match target {
                    Some(read) => tokio::task::spawn_blocking(move || read.execution_confirmed())
                        .await
                        .unwrap_or(false),
                    None => !retired && registry::execution_alive(record).await,
                };
                return if live {
                    Ok(None)
                } else {
                    Err(Indeterminate("restart execution end unconfirmed".into()))
                };
            }
        }
    }
    let turn = capture_turn(&shared, &provider, channel)
        .await
        .map_err(Refused)?;
    let transition = match transition.take() {
        Some(guard) => {
            if turn.is_some() {
                return Err(Refused("resume channel is busy or unverified".into()));
            }
            require_resume_idle(&shared, &provider, channel, &record.execution_nonce).await?;
            guard
        }
        None => shared
            .session_transition_locks
            .acquire(channel)
            .await
            .map_err(|_| Refused("transition busy".into()))?,
    };
    let actor = shared.mailbox_peek(channel);
    // With no turn left to compare, the row's dispatch is rechecked under the fence below.
    if !same_turn(turn.as_ref(), actor.as_ref()).await
        || expected.captured_dispatch
            && turn
                .as_ref()
                .is_some_and(|turn| turn.dispatch_id != expected.dispatch)
    {
        return Err(Refused("restart turn changed under transition".into()));
    }
    let shut = target.as_ref().map(HerdrTarget::termination_fence);
    let core = || CoreExecution::of(record).map(|core| core.fence());
    let fence = match shut.or_else(core) {
        Some(shut) => Arc::new(shut.map_err(|error| Refused(format!("restart fence: {error:?}")))?),
        None => {
            let probe = herdr_endpoints()
                .retired_probe(record)
                .ok_or_else(|| Refused("missing retired endpoint".into()))?;
            let (fence, proof) = tokio::task::spawn_blocking(move || probe.confirm())
                .await
                .map_err(|error| Indeterminate(error.to_string()))?
                .map_err(|error| Indeterminate(format!("retired restart proof: {error:?}")))?;
            if !proof.matches(record) {
                return Err(Refused("retired execution changed".into()));
            }
            Arc::new(fence)
        }
    };
    let unsent = UnsentClose((!retired).then(|| fence.clone()));
    #[cfg(any(test, feature = "test-support"))]
    run_probe(&AFTER_FENCE).await;
    if load(pool, &request.session_key).await.as_ref() != Ok(&row)
        || !http_force::dispatch_holds(pool, &row, Some(&expected)).await
    {
        return Err(Refused("restart row changed under fence".into()));
    }
    if idle_only {
        require_resume_idle(&shared, &provider, channel, &record.execution_nonce).await?;
    }
    if !retired {
        if execution_end((**record).clone()).await != ExecutionEnd::Ended {
            return Err(Indeterminate("restart end changed under fence".into()));
        }
        if load(pool, &request.session_key).await.as_ref() != Ok(&row)
            || !http_force::dispatch_holds(pool, &row, Some(&expected)).await
        {
            return Err(Refused("restart row changed after end proof".into()));
        }
        unsent.disarm();
        retire_confirmed(pool, &row, record).await?;
    }
    let token = turn.as_ref().map(|turn| turn.token.clone());
    let held = settle_and_release(
        &shared,
        &provider,
        &record.execution_nonce,
        turn,
        (transition, fence),
    )
    .await?;
    Ok(Some(RetiredExclusion::new(
        (held.0, held.1, actor, token),
        row,
        expected
            .captured_dispatch
            .then_some(expected.dispatch)
            .flatten(),
        provider,
        channel,
    )))
}
