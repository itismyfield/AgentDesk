use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::turn_presence::activity::unbound::dormancy_hook_test_support::{
    Site, Trace,
};
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::discord::{
    health::{self as turn_deliver, HealthRegistry},
    queue_io::human_input::HumanInputRequest,
    turn_presence::{activity, supervisor},
};
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

#[tokio::test(flavor = "current_thread")]
async fn u_active_entrypoints_collect_real_unbound_evidence_pg() {
    use crate::services::platform::tmux::session_inventory::test_support::ChannelProbeTrace;
    const CHANNEL: u64 = 69_180_099;
    let rig = Rig::new_on(make, CHANNEL, false, false).await;
    let shared = rig.shared.clone();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(CHANNEL);
    shared
        .core
        .lock()
        .await
        .sessions
        .get_mut(&channel)
        .unwrap()
        .channel_name = None;
    let _turn_mode = crate::services::tui_o::turn_mode::TestConfirmation::new(CHANNEL);
    let observer = Trace::new(CHANNEL);
    let inventory = ChannelProbeTrace::new(CHANNEL);
    assert!(shared.tmux_watchers.channel_binding(&channel).is_none());
    assert_eq!(
        activity::activity_now(&shared, &provider, channel)
            .await
            .reason,
        "no_session"
    );
    for site in [Site::Collect, Site::Scope, Site::Verdict] {
        assert!(observer.calls(site) > 0, "actual adapter missed {site:?}");
    }
    assert!(
        inventory.calls() > 0,
        "worker inventory had no positive witness"
    );
    assert!(
        crate::services::discord::mailbox_take_next_automatic_intervention(
            &shared, &provider, channel
        )
        .await
        .intervention
        .is_none()
    );
    let registry = HealthRegistry::new();
    turn_deliver::set_human_input_auth_for_tests(&shared, Some(1), vec![], false).await;
    shared.settings.write().await.allowed_channel_ids = vec![CHANNEL];
    registry.register("claude".into(), shared.clone()).await;
    let delivered = turn_deliver::deliver_human_input(
        &registry,
        HumanInputRequest {
            channel_id: channel,
            provider: provider.clone(),
            text: "active fixture".into(),
            author_id: 1,
            source: "test".into(),
            metadata: None,
            channel_name_hint: None,
        },
    )
    .await;
    assert!(
        matches!(delivered, Err(turn_deliver::HumanInputError::RuntimeUnavailable(ref detail)) if detail == "provider runtime is not ready"),
        "{delivered:?}"
    );
    assert_eq!(
        turn_deliver::external_turn_hold_for_start(Some(&registry), &provider, CHANNEL).await,
        None
    );
    let before = inventory.calls();
    supervisor::register(&provider, &[CHANNEL]);
    supervisor::spawn(shared.clone(), provider.clone());
    let status = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(status) = supervisor::status(CHANNEL) {
                if status["reason"] == "no_session" && inventory.calls() > before {
                    break status;
                }
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the real supervisor never published its active Unbound observation");
    assert_eq!(status["reason"], "no_session");
    assert!(!status["observed_at"].is_null());
}
