use crate::services::discord::adk_session;
use crate::services::discord::session_locator::{
    can_restore, candidates, channel_key, verified_thread_key,
};
use crate::services::discord::session_locator_fixture_test_support::PromotionRig;
use crate::services::provider::ProviderKind;

#[tokio::test]
async fn key_promotion_created_incarnation_and_candidate_seams_pg() {
    let rig = PromotionRig::new(81190301).await;
    let provider = ProviderKind::Claude;
    let hash = &rig.shared.token_hash;
    let channel = rig.channel.get();
    let candidates_for = async |name: &str| {
        candidates(Some(&rig.pool), hash, &provider, name, Some(channel))
            .await
            .unwrap()
    };
    let legacy = adk_session::build_legacy_session_key(&rig.name);
    assert_eq!(
        candidates_for("unrelated-preferred-name").await,
        [rig.key.clone(), legacy.clone()],
    );
    assert!(can_restore(&rig.shared, &provider, channel, &rig.old).await);
    let closed = sqlx::postgres::PgPoolOptions::new()
        .connect_with((*rig.pool.connect_options()).clone())
        .await
        .unwrap();
    closed.close().await;
    assert!(
        candidates(Some(&closed), hash, &provider, &rig.name, Some(channel))
            .await
            .is_err(),
        "the locator must not open another pool when its authoritative pool is closed",
    );
    let alias: i64 =
        sqlx::query_scalar("SELECT session_id FROM session_key_aliases WHERE session_key=$1")
            .bind(&rig.old)
            .fetch_one(&rig.pool)
            .await
            .unwrap();
    assert_eq!(alias, rig.id);
    sqlx::query("UPDATE sessions SET session_key=$1 WHERE id=$2")
        .bind(&legacy)
        .bind(rig.id)
        .execute(&rig.pool)
        .await
        .unwrap();
    assert_eq!(
        candidates_for("another-preference").await,
        [legacy, rig.key.clone()],
    );
    assert_eq!(
        rig.snapshot().await["active_turn_nonce"],
        "current-test-incarnation"
    );
    rig.finish().await;
}

#[tokio::test]
async fn key_promotion_live_and_foreign_namespace_keep_primary_and_execution_pg() {
    let rig = PromotionRig::new(81190306).await;
    let before = rig.snapshot().await;
    let provider = ProviderKind::Claude;
    let channel = rig.channel.get();
    let foreign =
        adk_session::build_namespaced_session_key("other-registration", &provider, &rig.name);
    sqlx::query(
        "INSERT INTO sessions (session_key, provider, identity_kind, discord_token_hash, channel_id, status)
         VALUES ($1, 'claude', 'discord_channel', 'other-registration', $2, 'idle')",
    )
    .bind(&foreign)
    .bind(channel.to_string())
    .execute(&rig.pool)
    .await
    .unwrap();
    assert_eq!(
        channel_key(&rig.shared, &provider, channel, foreign.clone()).await,
        Some(rig.key.clone()),
    );
    assert_eq!(
        verified_thread_key(&rig.shared, &provider, channel, foreign.clone()).await,
        Some(rig.key.clone()),
    );
    assert!(!can_restore(&rig.shared, &provider, channel, &foreign).await);
    assert!(!can_restore(&rig.shared, &provider, channel + 1, &rig.key).await);
    assert!(!can_restore(&rig.shared, &ProviderKind::Codex, channel, &rig.key).await);
    assert_eq!(rig.snapshot().await, before);
    rig.finish().await;
}
