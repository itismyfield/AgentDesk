use adk_discord::services::discord::gateway::ClassifiedOutboundEditError;
use adk_engine::services::discord::busy_followup_retry_store as store;
use adk_runtime::config::{TestEnvVarGuard, shared_test_env_lock};
use adk_runtime::services::provider::ProviderKind;
use agentdesk::router_test_support::apply_bound_notice_edit_result;
use poise::serenity_prelude::{ChannelId, MessageId};

#[test]
fn only_confirmed_missing_replaces_bound_busy_notice_4888() {
    let _lock = shared_test_env_lock()
        .lock()
        .unwrap_or_else(|poison| poison.into_inner());
    let root = tempfile::tempdir().expect("runtime root");
    let _guard =
        TestEnvVarGuard::set_path_after_shared_test_env_lock("AGENTDESK_ROOT_DIR", root.path());
    let provider = ProviderKind::Claude;
    let channel_id = ChannelId::new(100_000_004_888_401);
    let user_msg_id = MessageId::new(100_000_004_888_402);
    let notice = MessageId::new(100_000_004_888_403);
    store::bind_notice_if_absent(&provider, channel_id.get(), user_msg_id.get(), notice.get())
        .expect("bind notice");
    store::record_busy_retry(&provider, channel_id.get(), user_msg_id.get(), notice.get())
        .expect("seed aggregate retry count");

    for reason in [
        "429 rate limited",
        "500 server error",
        "503 unavailable",
        "network timeout",
    ] {
        assert_eq!(
            apply_bound_notice_edit_result(
                &provider,
                channel_id,
                user_msg_id,
                notice,
                Err(ClassifiedOutboundEditError::Other(reason.to_string())),
            ),
            Err(Some(notice))
        );
        let preserved = store::load(&provider, channel_id.get(), user_msg_id.get())
            .expect("ambiguous failure preserves binding");
        assert_eq!(preserved.notice_message_id, notice.get());
        assert_eq!(preserved.busy_retry_count, 1);
    }

    // Each lost card is replaced and the same budget continues until the sixth failure caps.
    for round in 1..store::MAX_BUSY_RETRY_COUNT {
        let card = MessageId::new(notice.get() + u64::from(round));
        let missing = ClassifiedOutboundEditError::ConfirmedMissing("404 (10008)".to_string());
        let previous = MessageId::new(card.get() - 1);
        let result = apply_bound_notice_edit_result(
            &provider,
            channel_id,
            user_msg_id,
            previous,
            Err(missing),
        );
        assert_eq!(result, Err(None));
        let rebound = store::bind_notice_if_absent(
            &provider,
            channel_id.get(),
            user_msg_id.get(),
            card.get(),
        )
        .expect("replacement binds");
        assert_eq!(rebound.notice_message_id, card.get(), "round {round}");
        assert_eq!(rebound.busy_retry_count, round, "round {round}");
        let charged =
            store::record_busy_retry(&provider, channel_id.get(), user_msg_id.get(), card.get())
                .expect("retry recorded");
        assert_eq!(charged.state.busy_retry_count, round + 1, "round {round}");
        assert_eq!(charged.capped, round + 1 == store::MAX_BUSY_RETRY_COUNT);
    }
    assert!(store::is_capped(
        &provider,
        channel_id.get(),
        user_msg_id.get()
    ));
}
