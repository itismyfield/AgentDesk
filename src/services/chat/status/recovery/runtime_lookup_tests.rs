use std::sync::Arc;

use crate::domain::ids::ChannelId;

use super::{
    HardStopRuntimeResult, stop_providerless_runtime_turn_preserving_watcher_strict_ownership,
    stop_runtime_turn_preserving_watcher,
};
use crate::domain::provider::ProviderKind;
use crate::services::chat::status::recovery::hard_stop_completion_event_tests::capture_warns_async;
use crate::services::chat::test_fixtures::v2_attempted_front;

#[tokio::test(flavor = "current_thread")]
async fn hard_stop_lookup_counts_the_v2_owner_waiting_input() {
    let provider = ProviderKind::Claude;
    for (channel, waiting) in [(4_800_901, true), (4_800_902, false)] {
        let channel = ChannelId::new(channel);
        let sibling = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        let owner = crate::services::chat::discord_fixture::make_shared_data_for_tests();
        v2_attempted_front(&owner, &provider, channel, waiting).await;
        let registry = crate::services::chat::outbound::registry::new_registry();
        registry
            .register(provider.as_str().to_string(), Arc::clone(&sibling))
            .await;

        let (unresolved, logs) = capture_warns_async(|| {
            let source = "v2_unresolved_test";
            let name = Some(provider.as_str());
            stop_runtime_turn_preserving_watcher(
                Some(&registry),
                name,
                Some(channel.get()),
                None,
                source,
            )
        })
        .await;
        assert_eq!(unresolved, HardStopRuntimeResult::default());
        assert_eq!(logs.contains("has_pending=true"), waiting, "{logs}");

        registry
            .register(provider.as_str().to_string(), Arc::clone(&owner))
            .await;
        let stop = stop_providerless_runtime_turn_preserving_watcher_strict_ownership;
        let resolved = stop(Some(&registry), channel.get(), "v2_owner_test").await;
        assert_eq!(
            resolved != HardStopRuntimeResult::default(),
            waiting,
            "{resolved:?}"
        );
        assert!(sibling.mailbox_peek(channel).is_none());
        let after = owner.mailbox(channel).snapshot().await;
        assert_eq!(after.queue_depth(), usize::from(waiting));
        assert!(after.holds_input(), "the hard stop keeps the owner's input");
    }
}
