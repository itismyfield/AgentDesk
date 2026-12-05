use super::*;
use crate::services::discord::make_shared_data_for_tests;
use crate::services::provider::ProviderKind;

// Input a V2 owner holds keeps cleanup away: a waiting input, and a front an attempt carries alike.
#[tokio::test]
async fn automatic_idle_keeps_input_the_v2_owner_holds() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let shared = make_shared_data_for_tests();
    let seed =
        crate::services::discord::relay_recovery::tests::orphan_token_finish::v2_attempted_front;
    for (channel, waiting) in [(7_268_305, true), (7_268_306, false)] {
        let channel = ChannelId::new(channel);
        seed(&shared, &ProviderKind::Codex, channel, waiting).await;
        assert!(!idle(&shared, channel.get()).await, "waiting={waiting}");
    }
}
