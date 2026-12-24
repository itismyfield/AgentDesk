//! Fixtures the turn and queue tests share: a Herdr-ready channel, bot runtimes and a busy channel.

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
        Self::new(channel, RuntimeHandoffKind::ClaudeTui)
    }

    pub(crate) fn codex(channel: u64) -> Self {
        Self::new(channel, RuntimeHandoffKind::CodexTui)
    }

    fn new(channel: u64, kind: RuntimeHandoffKind) -> Self {
        use crate::services::herdr_admission::{Admission, force_for_test};
        use crate::services::session_host::herdr_socket_rig_tests::NODE;
        let root = crate::config::runtime_root().expect("isolated fixture root");
        let (store, era) = crate::services::herdr_launch::o_store_for_test(&root, &[channel]);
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
        let stop = root.join("fixture-admission-off");
        Self {
            _hosts: crate::config::session_hosts::force_for_test(Some(NODE), &[(channel, NODE)]),
            _switch: crate::services::turn_host::force_switch_for_test(Some(true)),
            _codex: (kind == RuntimeHandoffKind::CodexTui)
                .then(|| crate::services::turn_host::force_codex_switch_for_test(Some(true))),
            _admission: force_for_test(Admission::new(true, Some(stop))),
            _owned: crate::services::tui_o::cutover::test_override::force_channels(&[(
                channel, kind,
            )]),
            _writer: crate::services::herdr_launch::force_writer_accepts(Some(true)),
            _intake: crate::services::tui_o::cutover::intake_route::test_probe::answer_with(
                move |id| id == channel,
            ),
        }
    }
}

/// A Claude bot on `channels`, owner 100 and allowed author 200, with `pool` for the host guard.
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

/// Ends the turn holding the channel's mailbox slot.
pub(crate) async fn end_turn(shared: &SharedData, channel: u64) {
    shared
        .mailboxes
        .handle(ChannelId::new(channel))
        .hard_stop()
        .await;
}

pub(crate) async fn queue_texts(shared: &SharedData, channel: u64) -> Vec<String> {
    let snapshot =
        crate::services::discord::mailbox_snapshot(shared, ChannelId::new(channel)).await;
    let queue = snapshot.intervention_queue.iter();
    queue.map(|item| item.text.clone()).collect()
}

/// A claim of `kind` on message `channel + 10`, as intake, a TUI-direct relay or a monitor takes it.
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
    _gateway: crate::services::discord::health::test_support::ReadyGatewayForTests,
    _active: Arc<CancelToken>,
}

pub(crate) async fn hold_busy_channel(shared: &SharedData, channel: u64) -> BusyChannel {
    use crate::services::discord::health::test_support::gateway_ready_for_tests;
    let gateway = gateway_ready_for_tests(shared, &[channel]).await;
    start_without_gateway(channel);
    BusyChannel {
        _gateway: gateway,
        _active: claim_kinded(shared, channel, ActiveTurnKind::UserOrAgent).await,
    }
}
