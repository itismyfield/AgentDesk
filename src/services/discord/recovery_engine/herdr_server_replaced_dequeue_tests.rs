use std::os::unix::net::UnixListener;

use poise::serenity_prelude::ChannelId;

use crate::services::discord::make_shared_data_for_tests_with_storage;
use crate::services::discord::recovery_engine::herdr_row_end::owner;
use crate::services::discord::recovery_engine::herdr_server_replaced::test_support::{CHANNEL, Fx};
use crate::services::provider::ProviderKind;
use crate::services::session_host::ServerWitness;

/// The automatic dequeue keeps the input queued behind a replaced server and dequeues as before
/// behind the granted one.
#[tokio::test(flavor = "current_thread")]
async fn the_dequeue_holds_only_behind_a_replaced_server_pg() {
    let fx = Fx::new(make_shared_data_for_tests_with_storage).await;
    fx.bound().await;
    let _listener = UnixListener::bind(fx.socket()).unwrap();
    let current = fx.current();
    let channel = ChannelId::new(CHANNEL);
    fx.grant(current.clone());
    assert!(!owner::hold_queue(&fx.shared, &ProviderKind::Claude, channel).await);
    fx.grant(ServerWitness {
        pid: current.pid + 1,
        ..current
    });
    assert!(owner::hold_queue(&fx.shared, &ProviderKind::Claude, channel).await);
    fx.close().await;
}
