use crate::db::dispatched_sessions::hosted_execution::HostedState;
use crate::db::dispatched_sessions::hosted_execution::test_support::{
    future_schema, owner, record, wire,
};
use crate::services::discord::host_defer_gate::tests::{Nameless, map_channel, postgres};
use crate::services::discord::host_key_derivation::test_support::seed_row;
use crate::services::discord::host_teardown_fixture_test_host::{shared_on, with_second_bot};
use crate::services::discord::host_teardown_gate::test_support::channel_key;
use crate::services::provider::ProviderKind;
use poise::serenity_prelude::ChannelId;

#[tokio::test]
async fn the_promote_gate_reads_the_channel_row_under_another_name_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let held = crate::services::discord::router::hosted_tui_promote_readiness_blocked;
    for (offset, state) in [HostedState::Pending, HostedState::Bound]
        .into_iter()
        .enumerate()
    {
        let channel = ChannelId::new(1_479_671_299_918_000_000 + offset as u64);
        map_channel(&shared, channel, &format!("new-display-name-{offset}")).await;
        let key = channel_key(&shared, &format!("old-logical-name-{offset}"));
        let mut identity = owner(&channel.get().to_string());
        identity.discord_token_hash = shared.token_hash.clone();
        seed_row(
            &pool,
            "claude",
            Some(shared.token_hash.as_str()),
            &key,
            channel.get(),
            Some(wire(&record(&identity, "canonical-nonce", state))),
        )
        .await;
        assert!(held(&shared, &provider, channel).await, "{state:?}");
    }
    db.drop().await;
}

#[tokio::test]
async fn the_promote_gate_leaves_a_hosted_channel_to_its_turn_host_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let configured = ChannelId::new(1_479_671_300_002_000_000);
    let unmapped = ChannelId::new(configured.get() + 1);
    let _hosts = crate::config::session_hosts::force_for_test(
        Some("test-node"),
        &[(configured.get(), "test-node")],
    );
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let held = crate::services::discord::router::hosted_tui_promote_readiness_blocked;
    assert!(!held(&shared, &provider, configured).await);
    let mut identity = owner(&unmapped.get().to_string());
    identity.discord_token_hash = shared.token_hash.clone();
    seed_row(
        &pool,
        "claude",
        Some(shared.token_hash.as_str()),
        &channel_key(&shared, "unknown-source"),
        unmapped.get(),
        Some(future_schema(&identity)),
    )
    .await;
    assert!(held(&shared, &provider, unmapped).await);
    pool.close().await;
    assert!(!held(&shared, &provider, configured).await);
    assert!(held(&shared, &provider, unmapped).await);
    db.drop().await;
}

#[tokio::test]
async fn the_promote_gate_reads_the_channel_row_with_no_channel_name_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let (db, pool) = postgres().await;
    let (shared, _registry) = with_second_bot(&pool, "typed-locator-second-bot").await;
    let provider = ProviderKind::Claude;
    let deferred = crate::services::discord::host_defer_gate::nameless_channel_deferred;
    let started = 1_479_671_300_085_000_000;
    for (offset, case) in Nameless::ALL.into_iter().enumerate() {
        let channel = started + offset as u64;
        case.seed(
            &pool,
            &shared.token_hash,
            "typed-locator-second-bot",
            channel,
            &format!("logical-{offset}"),
        )
        .await;
        let expected = matches!(
            case,
            Nameless::Hosted | Nameless::Future | Nameless::TwoRows
        );
        assert_eq!(
            deferred(&shared, &provider, channel).await,
            expected,
            "{case:?}"
        );
    }
    pool.close().await;
    assert!(deferred(&shared, &provider, started).await);
    db.drop().await;
}

#[tokio::test]
async fn unconfigured_promotion_never_returns_a_bound_local_execution_to_a_process_pg() {
    let _root = crate::config::TestRuntimeRootGuard::new();
    let _hosts = crate::config::session_hosts::force_for_test(Some("test-node"), &[]);
    let (db, pool) = postgres().await;
    let shared = shared_on(&pool).await;
    let provider = ProviderKind::Claude;
    let held = crate::services::discord::router::hosted_tui_promote_readiness_blocked;
    let channel = ChannelId::new(1_479_671_300_419_000_000);
    let mut identity = owner(&channel.get().to_string());
    identity.discord_token_hash = shared.token_hash.clone();
    identity.owner_node = "test-node".into();
    let mut execution = record(&identity, "local-bound", HostedState::Bound);
    execution.location.as_mut().unwrap().execution_node = "test-node".into();
    seed_row(
        &pool,
        "claude",
        Some(shared.token_hash.as_str()),
        &channel_key(&shared, "local-bound-owner"),
        channel.get(),
        Some(wire(&execution)),
    )
    .await;
    assert!(held(&shared, &provider, channel).await);
    db.drop().await;
}
