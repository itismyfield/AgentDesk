use super::http_force::{Expected, Released};
use super::*;
use crate::db::dispatched_session_canonical_identity::{
    CanonicalSessionIdentity, SessionIdentityKind,
};
use crate::services::discord::external_adopt::EXTERNAL_OWNED_NOTICE;
use crate::services::discord::turn_finalizer::active_supply::restart_ended;
use crate::services::herdr_launch::clear_epoch::Epoch;
use crate::services::session_host::operation_policy::terminate_enabled;
use crate::services::session_host::registry;
use futures::future::BoxFuture;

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
    capture_turn(shared, &provider, channel)
        .await
        .map_err(TerminationResult::Refused)?;
    Ok(Expected {
        owner: record.owner.clone(),
        captured_dispatch: dispatch.is_none(),
        dispatch,
    })
}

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
            require_resume_idle(&shared, channel, &record.execution_nonce).await?;
            guard
        }
        None => shared
            .session_transition_locks
            .acquire(channel)
            .await
            .map_err(|_| Refused("transition busy".into()))?,
    };
    let actor = shared.mailbox_peek(channel);
    if !same_turn(turn.as_ref(), actor.as_ref()).await
        || expected.captured_dispatch && expected.dispatch.is_some() && turn.is_some()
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
        require_resume_idle(&shared, channel, &record.execution_nonce).await?;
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

pub const REFUSED: &str = "세션을 재시작하지 않았습니다. 현재 세션을 안전하게 확인할 수 없습니다.";

pub enum Selected {
    Unread,
    Vacant,
    Refused(String),
    Target(Box<Target>),
}

pub struct Target {
    pub pool: PgPool,
    pub row: hosted_execution::HostedObservation,
    pub record: hosted_execution::HostedExecution,
    pub key: String,
    pub dispatch: Option<String>,
}

impl Target {
    pub fn live(&self) -> bool {
        self.record.state != HostedState::Retired
    }
}

const UNPLACED: &str = "세션을 재시작하지 않았습니다. 새 세션의 생성 응답을 아직 확인하지 못했습니다.\n메시지를 보내면 기존 경로가 이 상태를 해결합니다.";

pub async fn select(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Selected {
    let Some(pool) = shared.pg_pool.as_ref().cloned() else {
        return Selected::Refused(REFUSED.into());
    };
    let channel_key = channel.get().to_string();
    let row = match hosted_execution::load_hosted_execution_pg(
        &pool,
        HostedLookupKey::Canonical {
            provider: provider.as_str(),
            identity: CanonicalSessionIdentity {
                kind: SessionIdentityKind::DiscordChannel,
                discord_token_hash: &shared.token_hash,
                channel_id: &channel_key,
            },
        },
    )
    .await
    {
        HostedLookup::Found(row) => row,
        HostedLookup::Missing => return Selected::Vacant,
        HostedLookup::Unknown(_) => return Selected::Unread,
        HostedLookup::Conflict(_) => return Selected::Refused(REFUSED.into()),
    };
    let record = match &row.record {
        HostedRecord::Known(record) if record.external().is_some() => {
            return Selected::Refused(EXTERNAL_OWNED_NOTICE.into());
        }
        HostedRecord::Known(record) => record,
        HostedRecord::Legacy => return Selected::Vacant,
        _ => return Selected::Refused(REFUSED.into()),
    };
    if record.owner.provider != provider.as_str()
        || record.owner.discord_token_hash != shared.token_hash
        || record.owner.channel_id != channel_key
    {
        return Selected::Refused(REFUSED.into());
    }
    if record.location.is_none() && record.state != HostedState::Retired {
        return Selected::Refused(UNPLACED.into());
    }
    let local = crate::config::session_hosts::local_node();
    let foreign = Some(record.owner.owner_node.as_str()) != local.as_deref()
        || (record.location.as_ref())
            .is_some_and(|at| at.execution_node != record.owner.owner_node);
    if foreign {
        return Selected::Refused(REFUSED.into());
    }
    let key =
        match sqlx::query_scalar::<_, String>("SELECT session_key FROM sessions WHERE id = $1")
            .bind(row.session_id())
            .fetch_one(&pool)
            .await
        {
            Ok(key) => key,
            Err(_) => return Selected::Unread,
        };
    let dispatch =
        match hosted_execution::http_force::active_dispatch_pg(&pool, row.session_id()).await {
            Ok(dispatch) => dispatch,
            Err(_) => return Selected::Unread,
        };
    let record = record.clone();
    Selected::Target(Box::new(Target {
        pool,
        row,
        record: *record,
        key,
        dispatch,
    }))
}

pub async fn terminate_restart(
    shared: &Arc<SharedData>,
    target: Target,
    expected: Expected,
    epoch: Arc<Epoch>,
    reason: &str,
) -> Result<Applied, TerminationResult> {
    let runtime = shared.clone();
    let selected_pool = target.pool.clone();
    let id = target.row.session_id();
    end_exact(shared, target, expected, (reason, None), move |held| {
        async move { apply_restart(&runtime, held, &selected_pool, id, &epoch).await }.boxed()
    })
    .await
}

pub async fn end_exact<T, P>(
    shared: &Arc<SharedData>,
    target: Target,
    expected: Expected,
    (reason, mut transition): (&str, Option<tokio::sync::OwnedMutexGuard<()>>),
    postlude: P,
) -> Result<T, TerminationResult>
where
    T: Released,
    P: for<'a> FnOnce(&'a RetiredExclusion) -> BoxFuture<'a, T> + Send + 'static,
{
    let Target {
        pool,
        row,
        record,
        key,
        ..
    } = target;
    let registry = shared
        .health_registry()
        .ok_or_else(|| TerminationResult::Refused(REFUSED.into()))?;
    let request = || OperatorTerminate {
        session_key: key.clone(),
        execution_nonce: record.execution_nonce.clone(),
    };
    let recovered = recover_ended_with_transition(
        request(),
        expected.clone(),
        shared.clone(),
        &pool,
        &mut transition,
    )
    .await?;
    if let Some(held) = recovered {
        tracing::info!(
            sessions_row = row.session_id(),
            reason,
            "finished an execution that had already ended"
        );
        let applied = postlude(&held).await;
        drop(held);
        return Ok(applied.released().await);
    }
    let (result, applied) = http_force::terminate_for_http_with_transition(
        registry.as_ref(),
        pool,
        (request(), expected),
        reason,
        transition.map(|guard| (shared.clone(), guard)),
        postlude,
    )
    .await;
    applied.ok_or(result)
}

pub enum Applied {
    Vacant,
    Retired,
    Ended,
    Pending,
    Cleared,
    Failed,
}
impl Applied {
    pub fn response(&self) -> &'static str {
        match self {
            Self::Vacant => "종료할 활성 세션이 없어 새 세션으로 시작합니다.",
            Self::Retired => "기존 세션은 이미 종료되어 있습니다.",
            Self::Ended => "기존 세션 종료를 확인했습니다.",
            Self::Pending => "기존 세션을 종료했습니다. 답변 중 받은 글을 정리하고 있습니다.",
            Self::Cleared => "겹친 비우기 요청으로 재시작을 중단했습니다.",
            Self::Failed => {
                "기존 세션 종료를 확인했습니다.\n세션 정리를 마치지 못했습니다. 인사말 turn은 시작하지 못했습니다."
            }
        }
    }
}
impl Released for Applied {}

pub async fn apply_restart(
    shared: &Arc<SharedData>,
    held: &RetiredExclusion,
    pool: &PgPool,
    id: i64,
    epoch: &Epoch,
) -> Applied {
    if !epoch.unchanged() {
        return clear_selector(held, pool, id).await;
    }
    let settled = match held.execution() {
        Some(record) => restart_ended(shared, held.channel(), &record.execution_nonce).await,
        None => Ok(()),
    };
    let disconnected = held.disconnect_session_keeping_provider(pool).await;
    let disconnected = disconnected
        .inspect_err(|error| tracing::warn!(%error, "restart disconnect failed"))
        .is_ok_and(|written| written);
    if disconnected && !epoch.unchanged() {
        return clear_selector(held, pool, id).await;
    }
    match settled {
        Err(error) => {
            tracing::warn!(%error, "restart input settlement pending");
            Applied::Pending
        }
        Ok(()) if disconnected => Applied::Ended,
        Ok(()) => Applied::Failed,
    }
}
async fn clear_selector(held: &RetiredExclusion, pool: &PgPool, id: i64) -> Applied {
    let Some(record) = held.execution() else {
        return Applied::Failed;
    };
    let mut retired = record.clone();
    retired.state = HostedState::Retired;
    match hosted_execution::http_force::clear_retired_selector_pg(pool, id, &retired).await {
        Ok(true) => Applied::Cleared,
        Ok(false) | Err(_) => Applied::Failed,
    }
}
