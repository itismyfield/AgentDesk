//! The same committed begin and post-ACK reset for intake and headless starts.
use super::*;
use crate::services::discord::replay_policy::RetryPermit;
use crate::services::provider_hosting::ProviderSessionDriver;

pub(in crate::services::discord::router::message_handler) async fn begin(
    shared: &Arc<SharedData>,
    provider: &ProviderKind,
    inflight: &mut InflightTurnState,
    input: CanonicalInput,
    mut projection: PreparedEffectProjection,
    continuation: Option<RetryPermit>,
    scope: super::super::super::provider_dispatch::replay_scope::Scope,
) -> Result<(ReplayStart, bool), StartStop> {
    let channel = ChannelId::new(inflight.channel_id);
    if scope.driver == ProviderSessionDriver::TuiHosting
        || projection.binding["driver_scope"] == "tui-hosting"
    {
        if continuation.is_some() {
            return Err(StartStop::Consumed);
        }
        return Ok((ReplayStart::legacy(), false));
    }
    let Some(retry) = continuation else {
        return match shared.pg_pool.as_ref() {
            Some(pool) => admission::legacy_start(pool, &input)
                .await
                .map(|start| (start, false)),
            None => Ok((ReplayStart::legacy(), false)),
        };
    };
    let binding = projection
        .binding
        .as_object_mut()
        .ok_or_else(|| StartStop::Deferred("invalid start binding".into()))?;
    binding
        .entry("driver_scope")
        .or_insert_with(|| scope.driver.as_str().into());
    binding
        .entry("runtime_scope")
        .or_insert_with(|| scope.runtime.into());
    binding.entry("replay_version").or_insert(1.into());
    binding.entry("replay_mode").or_insert("protected".into());
    let pool = shared
        .pg_pool
        .as_ref()
        .ok_or_else(|| StartStop::Deferred("no replay store; retry this request".into()))?;
    if !replay_policy::live::permits_exact_retry(provider, scope.driver, scope.runtime) {
        return Err(StartStop::Consumed);
    }
    if crate::services::discord::inflight::load_inflight_state(provider, channel.get()).is_some() {
        return Err(StartStop::Deferred(
            "another turn's owner holds the channel".into(),
        ));
    }
    let start = admission::admit_retry(pool, &input, projection, retry).await?;
    inflight.replay_receipt_id = start.receipt_id();
    replay_policy::continuation_started();
    let mut core = shared.core.lock().await;
    let start = start
        .exact_reset(|| {
            if let Some(session) = core.sessions.get_mut(&channel) {
                session.clear_provider_session();
            }
            inflight.session_id = None;
        })
        .map_err(|_| StartStop::Consumed)?;
    Ok((start, true))
}
