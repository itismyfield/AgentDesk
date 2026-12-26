use std::sync::Arc;

use poise::serenity_prelude::{ChannelId, MessageId, UserId};

pub(crate) use super::inject::test_hook as inject_hook;
use crate::services::agent_protocol::RuntimeHandoffKind;
use crate::services::discord::SharedData;
use crate::services::discord::health::HealthRegistry;
use crate::services::provider::{CancelToken, ProviderKind};
use crate::services::turn_orchestrator::ActiveTurnKind;
pub(crate) use inject_hook::start_without_gateway;

pub(crate) struct HerdrReadyChannel {
    _hosts: crate::config::session_hosts::ForcedSessionHosts,
    _switch: crate::services::turn_host::ForcedSwitch,
    _codex: Option<crate::services::turn_host::ForcedCodexSwitch>,
    _admission: crate::services::herdr_admission::ForcedAdmission,
    _owned: crate::services::tui_o::cutover::test_override::ChannelsGuard,
    _writer: crate::services::herdr_launch::WriterAcceptsGuard,
    _intake: crate::services::tui_o::cutover::intake_route::test_probe::ProbeGuard,
}

impl HerdrReadyChannel {
    pub(crate) fn claude(channel: u64) -> Self {
        Self::new(&[channel], RuntimeHandoffKind::ClaudeTui)
    }

    pub(crate) fn codex(channel: u64) -> Self {
        Self::new(&[channel], RuntimeHandoffKind::CodexTui)
    }

    pub(crate) fn claude_many(channels: &[u64]) -> Self {
        Self::new(channels, RuntimeHandoffKind::ClaudeTui)
    }

    fn new(channels: &[u64], kind: RuntimeHandoffKind) -> Self {
        use crate::services::herdr_admission::{Admission, force_for_test};
        use crate::services::session_host::herdr_socket_rig_tests::NODE;
        let root = crate::config::runtime_root().expect("isolated fixture root");
        let (store, era) = crate::services::herdr_launch::o_store_for_test(&root, channels);
        for &channel in channels {
            let mut seeded = match store.open_channel(&era, channel).unwrap() {
                Some(seeded) => seeded,
                None => {
                    store
                        .init_fixture_channel(&crate::services::tui_o::store::Initialized {
                            initial_binding_seq: None,
                            policy_parent: None,
                            channel,
                            sources: Vec::new(),
                            initial_anchor: 1,
                            build_digest: "test".into(),
                            at: chrono::Utc::now(),
                        })
                        .unwrap();
                    store.open_channel(&era, channel).unwrap().unwrap()
                }
            };
            seeded.set_binding_checkpoint(1).unwrap();
        }
        let hosts: Vec<_> = channels.iter().map(|&channel| (channel, NODE)).collect();
        let owned: Vec<_> = channels.iter().map(|&channel| (channel, kind)).collect();
        let channels = channels.to_vec();
        let stop = root.join("fixture-admission-off");
        Self {
            _hosts: crate::config::session_hosts::force_for_test(Some(NODE), &hosts),
            _switch: crate::services::turn_host::force_switch_for_test(Some(true)),
            _codex: (kind == RuntimeHandoffKind::CodexTui)
                .then(|| crate::services::turn_host::force_codex_switch_for_test(Some(true))),
            _admission: force_for_test(Admission::new(true, Some(stop))),
            _owned: crate::services::tui_o::cutover::test_override::force_channels(&owned),
            _writer: crate::services::herdr_launch::force_writer_accepts(Some(true)),
            _intake: crate::services::tui_o::cutover::intake_route::test_probe::answer_with(
                move |id| channels.contains(&id),
            ),
        }
    }
}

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
    _herdr: Option<HerdrReadyChannel>,
    _gateway: crate::services::discord::health::test_support::ReadyGatewayForTests,
    _active: Arc<CancelToken>,
}

pub(crate) async fn hold_busy_channel(shared: &SharedData, channel: u64) -> BusyChannel {
    use crate::services::discord::health::test_support::gateway_ready_for_tests;
    use crate::services::discord::host_defer_gate::tests::map_channel;
    let gateway = gateway_ready_for_tests(shared, &[channel]).await;
    map_channel(shared, ChannelId::new(channel), "busy").await;
    BusyChannel {
        _herdr: match &shared.provider {
            ProviderKind::Claude => Some(HerdrReadyChannel::claude(channel)),
            ProviderKind::Codex => Some(HerdrReadyChannel::codex(channel)),
            _ => {
                start_without_gateway(channel);
                None
            }
        },
        _gateway: gateway,
        _active: claim_kinded(shared, channel, ActiveTurnKind::UserOrAgent).await,
    }
}
