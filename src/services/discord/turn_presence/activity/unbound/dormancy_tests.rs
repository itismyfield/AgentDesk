use crate::services::discord::make_shared_data_for_tests_with_storage as make;
use crate::services::discord::turn_presence::activity::unbound::dormancy_hook_test_support::{
    Site, Trace,
};
use crate::services::discord::turn_presence::activity::unbound::live::fixture_tests::Rig;
use crate::services::discord::{
    health::turn_deliver::external_turn_hold,
    turn_presence::{activity, supervisor},
};
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

#[tokio::test(flavor = "current_thread")]
async fn u_active_entrypoints_collect_real_unbound_evidence_pg() {
    const CHANNEL: u64 = 69_180_099;
    let rig = Rig::new_on(make, CHANNEL, true, false).await;
    let shared = rig.shared.clone();
    let provider = ProviderKind::Claude;
    let channel = ChannelId::new(CHANNEL);
    let _turn_mode = crate::services::tui_o::turn_mode::TestConfirmation::new(CHANNEL);
    let observer = Trace::new(CHANNEL);
    assert_eq!(
        activity::activity_now(&shared, &provider, channel)
            .await
            .reason,
        "no_session"
    );
    for site in [Site::Collect, Site::Scope, Site::Verdict] {
        assert!(observer.calls(site) > 0, "actual adapter missed {site:?}");
    }
    assert_eq!(external_turn_hold(&shared, &provider, channel).await, None);
    let before = observer.calls(Site::Verdict);
    supervisor::register(&provider, &[CHANNEL]);
    supervisor::spawn(shared.clone(), provider.clone());
    let status = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        loop {
            if let Some(status) = supervisor::status(CHANNEL) {
                if status["reason"] == "no_session" && observer.calls(Site::Verdict) > before {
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
    rig.close().await;
}
