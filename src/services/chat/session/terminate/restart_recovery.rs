use super::http_force::{Expected, Released};
use super::*;
use crate::services::chat::finish::active_supply::restart_ended;
use crate::services::chat::session_canonical_identity::lookup_hosted;
use crate::services::hosted_launch::clear_epoch::Epoch;
use crate::services::session_host::operation_policy::terminate_enabled;
use crate::services::session_host::registry;
use futures::future::BoxFuture;

pub async fn expected_for_restart(
    shared: &Arc<SharedData>,
    record: &HostedExecution,
    dispatch: Option<String>,
) -> Result<Expected, TerminationResult> {
    let (provider, channel) = owner_runtime(record)?;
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
        || !local_execution(record)
    {
        return Err(Refused("restart execution identity differs".into()));
    }
    let (provider, channel) = owner_runtime(record)?;
    let retired = record.state == HostedState::Retired;
    match execution_end((**record).clone()).await {
        ExecutionEnd::Ended => {}
        ExecutionEnd::ProviderAlive if !retired => return Ok(None),
        ExecutionEnd::ProviderAlive => return Err(TerminationResult::ProviderSurvivedClose),
        ExecutionEnd::Unconfirmed => {
            return Err(Indeterminate("restart execution end unconfirmed".into()));
        }
    }
    let turn = capture_turn(&shared, &provider, channel)
        .await
        .map_err(Refused)?;
    let transition =
        lock_transition(&shared, channel, record, turn.is_some(), transition.take()).await?;
    let actor = shared.mailbox_peek(channel);
    if !same_turn(turn.as_ref(), actor.as_ref()).await
        || expected.captured_dispatch && expected.dispatch.is_some() && turn.is_some()
    {
        return Err(Refused("restart turn changed under transition".into()));
    }
    let target = close_host(record)?;
    let fence = Arc::new(
        close_fence(record, target.as_deref())
            .map_err(|error| Refused(format!("restart fence: {error:?}")))?,
    );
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
        let ended = registry::end_left(record).await;
        ended.map_err(|why| Refused(format!("{why:?}")))?;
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

pub const NO_GREETING: &str = "인사말은 시작하지 못했어요.";

pub fn unconfirmed() -> String {
    format!("기존 세션 종료를 확인하지 못했어요.\n{NO_GREETING}")
}

pub const REFUSED: &str = "세션을 다시 시작하지 않았어요. 현재 세션을 안전하게 확인할 수 없어요.";

pub enum Selected {
    Unread,
    Vacant,
    External,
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

const UNPLACED: &str = "세션을 다시 시작하지 않았어요. 새 세션 생성 여부는 아직 확인하지 못했어요.\n글을 보내면 이어서 처리해요.";

pub async fn select(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    channel: ChannelId,
) -> Selected {
    let Some(pool) = shared.pg_pool.as_ref().cloned() else {
        return Selected::Refused(REFUSED.into());
    };
    let channel_key = channel.get().to_string();
    let row = match lookup_hosted(&pool, &shared.token_hash, provider.as_str(), &channel_key).await
    {
        HostedLookup::Found(row) => row,
        HostedLookup::Missing => return Selected::Vacant,
        HostedLookup::Unknown(_) => return Selected::Unread,
        HostedLookup::Conflict(_) => return Selected::Refused(REFUSED.into()),
    };
    let record = match &row.record {
        HostedRecord::Known(record) if record.external().is_some() => return Selected::External,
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
    if !record.direct && record.location.is_none() && record.state != HostedState::Retired {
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
            Self::Vacant => "실행 중인 세션이 없어요. 새 세션으로 시작해요.",
            Self::Retired => "기존 세션은 이미 끝나 있어요.",
            Self::Ended => "기존 세션 종료를 확인했어요.",
            Self::Pending => "기존 세션을 종료했어요. 답변 중 받은 글을 정리하고 있어요.",
            Self::Cleared => "겹친 세션 초기화 요청으로 다시 시작 요청을 취소했어요.",
            Self::Failed => "세션 정리를 마치지 못했어요.",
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
    let disconnected = match (disconnected, held.execution()) {
        (Ok(false), Some(record)) => {
            let retired = hosted_execution::HostedObservation::retired_pg(pool, id, record)
                .await
                .is_some();
            tracing::warn!(
                channel_id = held.channel().get(),
                retired,
                "the ended session row was not disconnected"
            );
            retired
        }
        (written, _) => written
            .inspect_err(|error| tracing::warn!(%error, "restart disconnect failed"))
            .is_ok_and(|written| written),
    };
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
    match hosted_execution::http_force::clear_after_retirement_pg(pool, id, record).await {
        Ok(true) => Applied::Cleared,
        Ok(false) | Err(_) => Applied::Failed,
    }
}
