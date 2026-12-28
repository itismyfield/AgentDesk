use std::sync::Arc;

use crate::domain::ids::{ChannelId, MessageId, UserId};

pub(crate) use super::inject::test_hook as inject_hook;
use crate::services::discord::SharedData;
use crate::services::discord::health::HealthRegistry;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::ActiveTurnKind;
pub(crate) use inject_hook::start_without_gateway;

pub(crate) use crate::services::discord::test_fixtures::HostedReadyChannel;

pub(crate) async fn register_inject_runtime(
    registry: &HealthRegistry,
    channels: &[u64],
    pool: Option<sqlx::PgPool>,
) -> Arc<SharedData> {
    register_inject_runtime_for_provider(registry, channels, pool, ProviderKind::Claude).await
}

pub(crate) async fn register_inject_runtime_for_provider(
    registry: &HealthRegistry,
    channels: &[u64],
    pool: Option<sqlx::PgPool>,
    provider: ProviderKind,
) -> Arc<SharedData> {
    let mut shared = crate::services::discord::make_shared_data_for_tests_with_storage(pool);
    Arc::get_mut(&mut shared).unwrap().provider = provider.clone();
    {
        let mut settings = shared.settings.write().await;
        settings.provider = provider.clone();
        settings.owner_user_id = Some(100);
        settings.allowed_user_ids = vec![200];
        settings.allowed_channel_ids = channels.to_vec();
    }
    registry
        .register(provider.as_str().to_string(), shared.clone())
        .await;
    shared
}

pub(crate) async fn end_turn(shared: &SharedData, channel: u64) {
    shared
        .mailboxes
        .handle(ChannelId::new(channel))
        .hard_stop()
        .await;
}

pub(crate) async fn queue_texts(shared: &SharedData, channel: u64) -> Vec<String> {
    let channel = ChannelId::new(channel);
    if let Some(handle) = shared.mailbox_peek(channel) {
        let queue = handle
            .v2_request(|slot| {
                Ok(slot.as_ref().map(|owner| {
                    owner
                        .snapshot
                        .items
                        .iter()
                        .map(|item| item.text.clone())
                        .collect()
                }))
            })
            .await
            .expect("the actual queue owner answered");
        if let Some(queue) = queue {
            return queue;
        }
    }
    crate::services::turn_orchestrator::read_channel_queue(
        &shared.provider,
        &shared.token_hash,
        channel,
    )
    .expect("the durable V2 queue is readable")
    .map_or_else(Vec::new, |snapshot| {
        snapshot
            .into_items()
            .into_iter()
            .map(|item| item.text)
            .collect()
    })
}

pub(crate) async fn claim_kinded(
    shared: &SharedData,
    channel: u64,
    kind: ActiveTurnKind,
) -> Arc<CancelToken> {
    let token = Arc::new(CancelToken::new());
    let (user, message) = (UserId::new(7), MessageId::new(channel + 10));
    let start = crate::services::discord::mailbox_try_start_turn_kinded;
    let channel = ChannelId::new(channel);
    assert!(start(shared, channel, token.clone(), user, message, kind).await);
    token
}

pub(crate) struct BusyChannel {
    _hosted: Option<HostedReadyChannel>,
    _gateway: crate::services::discord::health::test_support::ReadyGatewayForTests,
    _active: Arc<CancelToken>,
}

pub(crate) async fn hold_busy_channel(shared: &SharedData, channel: u64) -> BusyChannel {
    use crate::services::discord::health::test_support::gateway_ready_for_tests;
    use crate::services::discord::host_defer_gate::tests::map_channel;
    let gateway = gateway_ready_for_tests(shared, &[channel]).await;
    map_channel(shared, ChannelId::new(channel), "busy").await;
    BusyChannel {
        _hosted: match &shared.provider {
            ProviderKind::Claude => Some(HostedReadyChannel::claude(channel)),
            ProviderKind::Codex => Some(HostedReadyChannel::codex(channel)),
            _ => {
                start_without_gateway(channel);
                None
            }
        },
        _gateway: gateway,
        _active: claim_kinded(shared, channel, ActiveTurnKind::UserOrAgent).await,
    }
}
