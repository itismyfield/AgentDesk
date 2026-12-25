#[path = "outbound/confirmation/terminal_notice_tests.rs"]
mod terminal_notice_tests;

#[cfg(unix)]
#[path = "recovery_engine/herdr_reader_tests.rs"]
mod herdr_reader_tests;

#[cfg(test)]
#[cfg(unix)]
mod herdr_server_replaced_dequeue_tests {
    use std::os::unix::net::UnixListener;

    use poise::serenity_prelude::ChannelId;

    use crate::services::discord::make_shared_data_for_tests_with_storage;
    use crate::services::discord::recovery_engine::herdr_server_replaced;
    use crate::services::discord::recovery_engine::herdr_server_replaced::test_support::{
        CHANNEL, Fx,
    };
    use crate::services::provider::ProviderKind;
    use crate::services::session_host::ServerWitness;

    #[tokio::test(flavor = "current_thread")]
    async fn the_dequeue_holds_only_behind_a_replaced_server_pg() {
        let fx = Fx::new(make_shared_data_for_tests_with_storage).await;
        fx.bound().await;
        let _listener = UnixListener::bind(fx.socket()).unwrap();
        let current = fx.current();
        let channel = ChannelId::new(CHANNEL);
        fx.grant(current.clone());
        assert!(
            !herdr_server_replaced::holds_input(&fx.shared, &ProviderKind::Claude, channel)
                .await
                .is_some()
        );
        fx.grant(ServerWitness {
            pid: current.pid + 1,
            ..current
        });
        assert!(
            herdr_server_replaced::holds_input(&fx.shared, &ProviderKind::Claude, channel)
                .await
                .is_some()
        );
        fx.close().await;
    }
}
